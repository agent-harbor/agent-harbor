// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS17 end-to-end: `ah history search --source screen-activity`, the
//! `screen_activity_search` MCP tool and `GET
//! /api/v1/history/screen-activity/search` serve the screen-activity archive
//! through the daemon, under the session's grant, budget, masking and audit,
//! with images gated by the grant
//! (`specs/Screen-Activity-Archive.md` § "Layer 4: search";
//! `specs/Sensitive-Data-Sources.md` § "Delivery to agents").
//!
//! The daemon is a real `Server::with_state` over `DefaultServerDependencies`
//! and a real SQLite file, served on loopback with its token-only session
//! listener; the CLI and MCP surfaces are driven through the real `ah` binary
//! as a session runs it (with `AH_SESSION_TOKEN` and `AH_DAEMON_SESSION_URL`);
//! the REST surface is driven with plain HTTP carrying a real session
//! capability token. A real SDS16 archive index is seeded under a temp
//! directory and opened through the daemon's screen-activity provider.
//!
//! Mock justification: the chat-history master key comes from `FixedKeys`, a
//! constant key source, because the production loader would read or create a
//! key in this host's real OS credential store (the archive's own key custody
//! is the passphrase-locked archive, which the production live-capture loop
//! unlocks — still outstanding in SDS16, so the test's provider holds the
//! fixture passphrase). Every account, token, secret, app, URL and captured
//! text is an invented fixture; the host's real $HOME, keyring, display and
//! daemon are never touched.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::data_sources::{
    DataAccessPolicy, ReadBudget, SCREEN_ACTIVITY_SOURCE, SourceAccessPolicy, SourceAgentPolicy,
};
use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, SymmetricKey, TenantContext};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::screen_archive::{PassphraseScreenArchives, SCREEN_ACTIVITY_IMAGES_GRANT};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use ah_screen_archive::{
    Archive, EntryTextSource, ScreenActivityIndex, ScreenActivityQuery, ScreenEntry, TrustMode,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

/// A searchable word every fixture entry shares, so one query returns them all.
const CORPUS_WORD: &str = "kestrel";
/// The sentinel the required-grant test finds a granted session by.
const SENTINEL_WORD: &str = "peregrine";
/// An invented GitHub token the masking must catch and never quote.
const SECRET: &str = "ghp_Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";
/// The archive passphrase the fixture provider holds (never a real secret).
const PASSPHRASE: &[u8] = b"sds17-fixture-archive-passphrase";
/// Fixture keyframe bytes (not a real PNG; the delivery layer only base64s it).
const KEYFRAME: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x01, 0x02, 0x03,
];

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5D; 32]))
    }
}

struct Daemon {
    base: String,
    session_url: String,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    db: Arc<ah_local_db::Database>,
    runtime: tokio::runtime::Runtime,
    http: reqwest::Client,
    _temp: tempfile::TempDir,
}

/// Build a fixture entry. `captured_at` is RFC 3339; `image` attaches a
/// keyframe.
#[allow(clippy::too_many_arguments)] // a test fixture builder for every entry field
fn entry(
    id: &str,
    app_name: &str,
    window: Option<&str>,
    url: Option<&str>,
    session: Option<&str>,
    text: &str,
    captured_at: &str,
    image: bool,
) -> ScreenEntry {
    ScreenEntry {
        entry_id: id.to_string(),
        captured_at: chrono::DateTime::parse_from_rfc3339(captured_at)
            .expect("rfc3339")
            .with_timezone(&chrono::Utc),
        app_id: Some(format!("{app_name}.id")),
        app_name: app_name.to_string(),
        window_title: window.map(str::to_string),
        url: url.map(str::to_string),
        text: text.to_string(),
        text_source: EntryTextSource::Accessibility,
        session: session.map(str::to_string),
        preceding_action: None,
        keyframe_png: image.then(|| KEYFRAME.to_vec()),
    }
}

/// The fixture entries, each carrying `CORPUS_WORD` so one query lists them.
fn fixture_entries() -> Vec<ScreenEntry> {
    vec![
        // The sentinel entry, with the secret in its text.
        entry(
            "e-sentinel",
            "Firefox",
            Some("Inbox — Mail"),
            Some("https://mail.example.invalid/inbox"),
            None,
            &format!("{CORPUS_WORD} {SENTINEL_WORD} the log token is {SECRET} ok"),
            "2026-10-20T08:00:00Z",
            false,
        ),
        // An entry with a keyframe image, for image gating.
        entry(
            "e-image",
            "ImageViewer",
            Some("Screenshot"),
            None,
            None,
            &format!("{CORPUS_WORD} a captured frame of the review"),
            "2026-10-20T09:00:00Z",
            true,
        ),
        // Filter fixtures: a distinct app, window, url and session each.
        entry(
            "e-app",
            "SlackDesktop",
            Some("general"),
            None,
            None,
            &format!("{CORPUS_WORD} application marker"),
            "2026-10-20T10:00:00Z",
            false,
        ),
        entry(
            "e-window",
            "Terminal",
            Some("Build Output Pane"),
            None,
            None,
            &format!("{CORPUS_WORD} window marker"),
            "2026-10-20T11:00:00Z",
            false,
        ),
        entry(
            "e-url",
            "Chromium",
            Some("Docs"),
            Some("https://docs.example.invalid/unique-page"),
            None,
            &format!("{CORPUS_WORD} address marker"),
            "2026-10-20T12:00:00Z",
            false,
        ),
        entry(
            "e-session",
            "Editor",
            Some("main.rs"),
            None,
            Some("agent-session-77"),
            &format!("{CORPUS_WORD} session marker"),
            "2026-10-21T08:00:00Z",
            false,
        ),
    ]
}

impl Daemon {
    fn start(policy: DataAccessPolicy) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let temp = tempfile::tempdir().expect("tempdir");
        let archive_base = temp.path().join("screen-archives");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            data_access_policy: policy,
            ..ServerConfig::default()
        };
        let archive_base_for_seed = archive_base.clone();
        let (base, session_url, sdk_tokens, ui_auth, session_store, db) =
            runtime.block_on(async move {
                let deps =
                    DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
                let (mut state, _aborts) = deps.into_state_with_abort_handles();
                state.chat_history_keys = Arc::new(FixedKeys);

                // Seed a real SDS16 archive index for the personal trust mode.
                let archive =
                    Archive::create(&archive_base_for_seed, TrustMode::Personal, PASSPHRASE)
                        .expect("create archive");
                let unlocked = archive.unlock(PASSPHRASE).expect("unlock");
                let index =
                    ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
                        .await
                        .expect("open index");
                for e in fixture_entries() {
                    index.insert_entry(&e, 1).await.expect("insert entry");
                }

                // Install the screen-activity provider on the daemon's
                // data-access state before it is shared.
                let provider = Arc::new(PassphraseScreenArchives::new(
                    archive_base_for_seed.clone(),
                    PASSPHRASE.to_vec(),
                ));
                Arc::get_mut(&mut state.data_access)
                    .expect("data_access is uniquely held at wiring time")
                    .set_screen_activity_archives(provider);

                let sdk_tokens = Arc::clone(&state.sdk_tokens);
                let ui_auth = Arc::clone(&state.ui_auth);
                let session_store = Arc::clone(&state.session_store);
                let db = Arc::clone(&state.db);
                let server = Server::with_state(config.clone(), state).await.expect("server");
                let bound = server.bind().await.expect("bind");
                let base = format!("http://{}", bound.local_addr());
                let listener =
                    tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
                let session_url = format!("http://{}", listener.local_addr().expect("addr"));
                let bound = bound.with_session_listener(listener);
                tokio::spawn(async move {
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
                        "daemon did not start"
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                (base, session_url, sdk_tokens, ui_auth, session_store, db)
            });
        Self {
            base,
            session_url,
            sdk_tokens,
            ui_auth,
            session_store,
            db,
            runtime,
            http: reqwest::Client::new(),
            _temp: temp,
        }
    }

    /// A live session with default governance (any account), and its
    /// capability token listing `sources`.
    fn token(&self, sources: &[&str]) -> String {
        let id = self.runtime.block_on(async {
            let id = self
                .session_store
                .create_session(&task_request())
                .await
                .expect("session")
                .pop()
                .expect("id");
            let rows = ah_local_db::SessionStore::for_database(&self.db, &TenantContext::default());
            assert!(
                rows.record_account_affinity(
                    &id,
                    &ah_domain_types::SessionAccountAffinity::default()
                )
                .await
                .expect("affinity")
            );
            id
        });
        self.sdk_tokens
            .mint_session_capability_token(
                &id,
                &sources.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
            .expect("token")
    }

    /// `GET path` on the session listener with `token` (a screen-activity read).
    fn agent(&self, token: &str, path: &str) -> (StatusCode, Value, String) {
        self.get(
            &self.session_url,
            path,
            Some(format!("AhSessionToken {token}")),
        )
    }

    /// `GET path` on the main port with a fresh GUI token (the human surface).
    fn ui(&self, path: &str) -> (StatusCode, Value, String) {
        let token = self.ui_auth.mint(UiCredentialKind::GuiToken).expect("gui token");
        self.get(&self.base, path, Some(format!("AhUiToken {token}")))
    }

    fn get(&self, base: &str, path: &str, auth: Option<String>) -> (StatusCode, Value, String) {
        self.runtime.block_on(async {
            let mut request = self.http.get(format!("{base}{path}"));
            if let Some(auth) = auth {
                request = request.header(header::AUTHORIZATION, auth);
            }
            let response = request.send().await.expect("request");
            let status = response.status();
            let text = response.text().await.expect("body");
            (
                status,
                serde_json::from_str(&text).unwrap_or(Value::Null),
                text,
            )
        })
    }

    /// The data-source read records of the audit log, oldest first.
    fn reads(&self) -> Vec<Value> {
        let (status, body, text) = self.ui("/api/v1/audit/data-sources?verify=true&limit=1000");
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(
            body["chain"]["verified"], true,
            "audit chain verifies: {text}"
        );
        let mut reads: Vec<Value> = body["records"]
            .as_array()
            .expect("records")
            .iter()
            .filter(|r| r["verb"] == "data-source.read")
            .cloned()
            .collect();
        reads.reverse();
        reads
    }
}

fn problem(body: &Value) -> Option<&str> {
    body["type"].as_str().and_then(|k| k.rsplit('/').next())
}

fn entry_ids(body: &Value) -> Vec<String> {
    body["entries"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .map(|e| e["entryId"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn granted_policy() -> DataAccessPolicy {
    DataAccessPolicy::default()
        .with_agent_policy(SCREEN_ACTIVITY_SOURCE, SourceAgentPolicy::granted())
}

// ===========================================================================
// The plan's test: a session without a screen-activity grant gets no result
// on ANY path (CLI, MCP, REST); a granted session finds a fixture entry.
// ===========================================================================

#[test]
fn test_screen_activity_requires_grant() {
    let daemon = Daemon::start(granted_policy());
    let home = tempfile::tempdir().expect("home");
    let search_path = format!("/api/v1/history/screen-activity/search?q={SENTINEL_WORD}");

    // --- REST ---
    let ungranted = daemon.token(&[]);
    let (status, body, text) = daemon.agent(&ungranted, &search_path);
    assert_eq!(status, StatusCode::FORBIDDEN, "REST no-grant: {text}");
    assert_eq!(problem(&body), Some("data-source-not-granted"), "{text}");
    assert!(
        !text.contains(SENTINEL_WORD),
        "no-grant leaked the entry: {text}"
    );

    let granted = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);
    let (status, body, text) = daemon.agent(&granted, &search_path);
    assert_eq!(status, StatusCode::OK, "REST granted: {text}");
    assert_eq!(
        entry_ids(&body),
        ["e-sentinel"],
        "granted positive control: {text}"
    );

    // --- CLI (the real `ah` binary) ---
    let cli = |token: &str, args: &[&str]| {
        run(&mut ah(
            home.path(),
            Some(token),
            Some(&daemon.session_url),
            args,
        ))
    };
    let out = cli(
        &ungranted,
        &[
            "history",
            "search",
            SENTINEL_WORD,
            "--source",
            "screen-activity",
        ],
    );
    assert!(!out.status.success(), "CLI no-grant must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("403 data-source-not-granted"),
        "CLI no-grant: {stderr}"
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains(SENTINEL_WORD));

    let out = cli(
        &granted,
        &[
            "history",
            "search",
            SENTINEL_WORD,
            "--source",
            "screen-activity",
            "--json",
        ],
    );
    let json = ok_stdout(&out, "cli granted");
    let results: Value = serde_json::from_str(&json).expect("json");
    assert_eq!(
        entry_ids(&results),
        ["e-sentinel"],
        "CLI granted positive control: {json}"
    );

    // --- MCP (the real `ah mcp history` subprocess) ---
    let call_search = |token: &str| {
        mcp_session(
            home.path(),
            token,
            &daemon.session_url,
            &[call(
                1,
                "screen_activity_search",
                json!({"query": SENTINEL_WORD}),
            )],
        )
    };
    let responses = call_search(&ungranted);
    let result = &responses[0]["result"];
    assert_eq!(result["isError"], true, "MCP no-grant: {result}");
    assert_eq!(result["structuredContent"]["status"], 403);
    assert!(!responses[0].to_string().contains(SENTINEL_WORD));

    let responses = call_search(&granted);
    let result = &responses[0]["result"];
    assert_eq!(result["isError"], false, "MCP granted: {result}");
    assert_eq!(
        result["structuredContent"]["entries"][0]["entryId"], "e-sentinel",
        "MCP granted positive control: {result}"
    );
}

// ===========================================================================
// Masking, budget charge and audit on a screen-activity read.
// ===========================================================================

#[test]
fn screen_activity_read_is_masked_budgeted_and_audited() {
    let daemon = Daemon::start(granted_policy());
    let token = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);

    let (status, body, text) = daemon.agent(
        &token,
        &format!("/api/v1/history/screen-activity/search?q={SENTINEL_WORD}"),
    );
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(entry_ids(&body), ["e-sentinel"]);
    // Masking: the secret is replaced by a typed placeholder, never quoted.
    assert!(!text.contains(SECRET), "the read leaked the secret: {text}");
    assert!(
        body["entries"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[masked: github-token")),
        "the secret is masked in place: {text}"
    );

    // Audit + budget: the read is recorded with the charge, and the record
    // carries neither the query nor the content.
    let reads = daemon.reads();
    let read = reads
        .iter()
        .find(|r| r["resource"] == "history/screen-activity/search" && r["decision"] == "allow")
        .unwrap_or_else(|| panic!("an audited screen-activity read: {reads:?}"));
    let detail = &read["detail"];
    assert_eq!(detail["principal"]["kind"], "agent-session");
    assert_eq!(detail["search"], true);
    assert!(
        detail["snippets"].as_u64().unwrap_or(0) >= 1,
        "charged a snippet: {detail}"
    );
    assert!(
        detail["bytes"].as_u64().unwrap_or(0) > 0,
        "charged bytes: {detail}"
    );
    assert!(
        detail["masked"].as_u64().unwrap_or(0) >= 1,
        "recorded the mask count: {detail}"
    );
    assert!(
        !read.to_string().contains(SENTINEL_WORD),
        "audit holds no query"
    );
    assert!(!read.to_string().contains(SECRET), "audit holds no secret");
}

// ===========================================================================
// Masking hides the secret from *matching*, not only from display: a search
// for a masked secret is neither matched nor quoted (the SDS3 contract
// `masked_content_is_neither_matched_nor_quoted`, upheld for screen activity).
// ===========================================================================

#[test]
fn screen_activity_masked_secret_is_neither_matched_nor_quoted() {
    let daemon = Daemon::start(granted_policy());
    let token = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);

    // An agent search for the masked secret's literal text finds nothing: the
    // mask hides the entry from matching, not merely from display, so the
    // search cannot serve as an existence oracle for the secret.
    let (status, body, text) = daemon.agent(
        &token,
        &format!("/api/v1/history/screen-activity/search?q={SECRET}"),
    );
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        entry_ids(&body).is_empty(),
        "a masked secret was matched (existence oracle): {text}"
    );
    // "Nor quoted": the secret must not appear in any returned entry's content
    // (its text or any masked column). The response's `query` field echoes the
    // caller's own input back to the same caller and is not archived content,
    // so the contract is asserted on the entries, not on the whole body.
    assert!(
        body["entries"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .all(|entry| { !entry.to_string().contains(SECRET) }),
        "a returned entry quoted the secret: {text}"
    );

    // Non-vacuous control 1: the same agent, searching a non-secret word of the
    // very same entry, does get it back — the entry is present and searchable,
    // so it was the mask, not an empty archive, that hid the secret.
    let (status, body, text) = daemon.agent(
        &token,
        &format!("/api/v1/history/screen-activity/search?q={SENTINEL_WORD}"),
    );
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(entry_ids(&body), ["e-sentinel"], "{text}");

    // Non-vacuous control 2: the secret IS in the archive's index and matches
    // there over unmasked text, proving the mask — not an indexing gap — is
    // what hid it from the agent. This mirrors SDS3's `Unfiltered` control.
    let base = daemon._temp.path().join("screen-archives");
    let hits = daemon.runtime.block_on(async {
        let archive = Archive::open(&base, TrustMode::Personal).expect("open archive");
        let unlocked = archive.unlock(PASSPHRASE).expect("unlock");
        let index = ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
            .await
            .expect("open index");
        let expression = ah_local_db::history::query::HistoryQuery::parse(SECRET)
            .expect("parse")
            .fts_word_expression();
        index
            .query(&ScreenActivityQuery {
                text: Some(expression),
                limit: 100,
                ..ScreenActivityQuery::default()
            })
            .await
            .expect("index query")
    });
    let ids: Vec<&str> = hits.iter().map(|e| e.entry_id.as_str()).collect();
    assert_eq!(ids, ["e-sentinel"], "the secret matches in the raw index");
}

#[test]
fn screen_activity_read_budget_is_enforced() {
    // One snippet per matching entry; a query matching one entry, a budget of
    // two, so the third search is refused (an agent never steps up).
    let budget = SourceAccessPolicy {
        read_budget: ReadBudget {
            sessions_per_hour: 100,
            snippets_per_hour: 2,
            bytes_per_hour: 4 * 1024 * 1024,
        },
        ..SourceAccessPolicy::default()
    };
    let policy = granted_policy().with_source(SCREEN_ACTIVITY_SOURCE, budget);
    let daemon = Daemon::start(policy);
    let token = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);
    let path = format!("/api/v1/history/screen-activity/search?q={SENTINEL_WORD}");
    for attempt in 0..2 {
        let (status, _b, text) = daemon.agent(&token, &path);
        assert_eq!(status, StatusCode::OK, "read {attempt}: {text}");
    }
    let (status, body, text) = daemon.agent(&token, &path);
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{text}");
    assert_eq!(problem(&body), Some("read-budget-exhausted"), "{text}");
    assert!(!text.contains(SENTINEL_WORD));
}

// ===========================================================================
// Image gating by the grant.
// ===========================================================================

#[test]
fn images_are_returned_only_when_the_grant_allows_them() {
    let daemon = Daemon::start(granted_policy());
    let path = "/api/v1/history/screen-activity/search?q=captured";

    // Text-only grant: the image entry comes back without its keyframe.
    let text_only = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);
    let (status, body, text) = daemon.agent(&text_only, path);
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(entry_ids(&body), ["e-image"], "{text}");
    assert_eq!(body["imagesAllowed"], false, "{text}");
    assert_eq!(body["entries"][0]["imageIncluded"], false, "{text}");
    assert!(
        body["entries"][0]["imagePngBase64"].is_null(),
        "no image under a text grant: {text}"
    );

    // Image-allowing grant: the keyframe is returned, base64 of the bytes.
    let with_images = daemon.token(&[SCREEN_ACTIVITY_SOURCE, SCREEN_ACTIVITY_IMAGES_GRANT]);
    let (status, body, text) = daemon.agent(&with_images, path);
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(body["imagesAllowed"], true, "{text}");
    assert_eq!(body["entries"][0]["imageIncluded"], true, "{text}");
    let b64 = body["entries"][0]["imagePngBase64"].as_str().expect("image base64");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD.decode(b64).expect("decode");
    assert_eq!(decoded, KEYFRAME, "the keyframe round-trips: {text}");
}

// ===========================================================================
// Filters: time, app, window, URL and session each narrow results.
// ===========================================================================

#[test]
fn filters_narrow_the_results() {
    let daemon = Daemon::start(granted_policy());
    let token = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);
    let search = |q: &str| {
        let (status, body, text) = daemon.agent(
            &token,
            &format!("/api/v1/history/screen-activity/search?{q}"),
        );
        assert_eq!(status, StatusCode::OK, "{text}");
        entry_ids(&body)
    };

    // Baseline: every fixture entry matches the corpus word.
    let all = search(&format!("q={CORPUS_WORD}&limit=100"));
    assert!(all.len() >= 6, "baseline matches all fixtures: {all:?}");

    // App filter.
    assert_eq!(
        search(&format!("q={CORPUS_WORD}&app=SlackDesktop")),
        ["e-app"]
    );
    // Window filter.
    assert_eq!(
        search(&format!("q={CORPUS_WORD}&window=Build%20Output")),
        ["e-window"]
    );
    // URL filter.
    assert_eq!(
        search(&format!("q={CORPUS_WORD}&url=unique-page")),
        ["e-url"]
    );
    // Session filter.
    assert_eq!(
        search(&format!("q={CORPUS_WORD}&session=agent-session-77")),
        ["e-session"]
    );
    // Time filter: only the single entry on the later day.
    assert_eq!(
        search(&format!(
            "q={CORPUS_WORD}&after=2026-10-21T00:00:00Z&limit=100"
        )),
        ["e-session"]
    );
    // A before bound excludes the later-day entry.
    let before = search(&format!(
        "q={CORPUS_WORD}&before=2026-10-20T23:59:59Z&limit=100"
    ));
    assert!(
        !before.contains(&"e-session".to_string()),
        "before excludes the later entry: {before:?}"
    );
    assert!(before.contains(&"e-sentinel".to_string()), "{before:?}");
}

// ===========================================================================
// Harness: the real `ah` binary and `ah mcp history`.
// ===========================================================================

fn ah(home: &std::path::Path, token: Option<&str>, url: Option<&str>, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(args)
        .env("HOME", home)
        .env("AH_HOME", home.join("ah-home"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .env_remove("AH_SESSION_TOKEN")
        .env_remove("AH_DAEMON_SESSION_URL")
        .env_remove("AH_DATA_SOURCE_GRANT");
    if let Some(token) = token {
        command.env("AH_SESSION_TOKEN", token);
    }
    if let Some(url) = url {
        command.env("AH_DAEMON_SESSION_URL", url);
    }
    command
}

fn run(command: &mut Command) -> Output {
    command.reliable_output().expect("run ah")
}

fn ok_stdout(output: &Output, what: &str) -> String {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
}

/// Speak MCP to `ah mcp history`: send `requests`, one per line, read one
/// response per request that has an id.
fn mcp_session(home: &std::path::Path, token: &str, url: &str, requests: &[Value]) -> Vec<Value> {
    let mut child = ah(home, Some(token), Some(url), &["mcp", "history", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah mcp history");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for request in requests {
            writeln!(stdin, "{request}").expect("write request");
        }
    }
    drop(child.stdin.take());
    let output = child.reliable_wait_with_output().expect("mcp output");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON-RPC response per line"))
        .collect()
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS17 screen-activity fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds17-fixture".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}
