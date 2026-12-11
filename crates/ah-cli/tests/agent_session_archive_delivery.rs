// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS18 governed delivery: an `agent-session` screen archive is reachable
//! through the same SDS17 delivery path as the personal archive — `GET
//! /api/v1/history/screen-activity/search?mode=agent-session` — under the
//! session's `screen-activity` grant, read budget, masking and audit, and a
//! session with no grant gets nothing. Each served entry carries its agent
//! session and the preceding-action link the task-view timeline reviews
//! (`specs/Screen-Activity-Archive.md` § "Layer 2: the capture tool",
//! § "Layer 4: search"; `specs/Sensitive-Data-Sources.md` § SDS18).
//!
//! The daemon is a real `Server::with_state` over `DefaultServerDependencies`
//! and a real SQLite file, served on loopback with its token-only session
//! listener; the REST surface is driven with plain HTTP carrying a real session
//! capability token. A real SDS16 **agent-session** archive index is seeded
//! under a temp directory and opened through the daemon's screen-activity
//! provider.
//!
//! Mock justification: the chat-history master key comes from `FixedKeys`, a
//! constant key source, because the production loader would read or create a
//! key in this host's real OS credential store (the archive's own key custody
//! is the passphrase-locked archive the SDS16 live-capture loop unlocks — still
//! outstanding, so the test provider holds the fixture passphrase). Every
//! account, token, secret, app, URL, session id, action id and captured text is
//! an invented fixture; the host's real $HOME, keyring, display and daemon are
//! never touched.

use std::sync::Arc;
use std::time::Duration;

use ah_config_types::data_sources::{DataAccessPolicy, SCREEN_ACTIVITY_SOURCE, SourceAgentPolicy};
use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, SymmetricKey, TenantContext};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::screen_archive::PassphraseScreenArchives;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use ah_screen_archive::{Archive, EntryTextSource, ScreenActivityIndex, ScreenEntry, TrustMode};
use reqwest::{StatusCode, header};
use serde_json::Value;

/// A searchable word every fixture entry shares.
const CORPUS_WORD: &str = "kestrel";
/// The sentinel the required-grant test finds a granted session by.
const SENTINEL_WORD: &str = "peregrine";
/// An invented GitHub token the masking must catch and never quote.
const SECRET: &str = "ghp_Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";
/// The agent session the fixture entries belong to.
const SESSION_ID: &str = "agent-session-sds18-delivery";
/// The action the sentinel entry is linked to.
const SENTINEL_ACTION: &str = "act-open-mail-7731";
/// The archive passphrase the fixture provider holds (never a real secret).
const PASSPHRASE: &[u8] = b"sds18-fixture-agent-session-passphrase";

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

fn entry(
    id: &str,
    app_name: &str,
    text: &str,
    captured_at: &str,
    preceding_action: Option<&str>,
) -> ScreenEntry {
    ScreenEntry {
        entry_id: id.to_string(),
        captured_at: chrono::DateTime::parse_from_rfc3339(captured_at)
            .expect("rfc3339")
            .with_timezone(&chrono::Utc),
        app_id: Some(format!("{app_name}.id")),
        app_name: app_name.to_string(),
        window_title: Some("fixture".to_string()),
        url: None,
        text: text.to_string(),
        text_source: EntryTextSource::Accessibility,
        session: Some(SESSION_ID.to_string()),
        preceding_action: preceding_action.map(str::to_string),
        keyframe_png: None,
    }
}

/// The agent-session fixture entries, each carrying `CORPUS_WORD`.
fn fixture_entries() -> Vec<ScreenEntry> {
    vec![
        entry(
            "e-sentinel",
            "Firefox",
            &format!("{CORPUS_WORD} {SENTINEL_WORD} the log token is {SECRET} ok"),
            "2026-10-20T08:00:00Z",
            Some(SENTINEL_ACTION),
        ),
        entry(
            "e-build",
            "Terminal",
            &format!("{CORPUS_WORD} build output after the run"),
            "2026-10-20T09:00:00Z",
            Some("act-run-build-8820"),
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

                // Seed a real SDS16 archive index for the AGENT-SESSION trust
                // mode (not personal): the archive is encrypted to the
                // launching user's agent-session key.
                let archive =
                    Archive::create(&archive_base_for_seed, TrustMode::AgentSession, PASSPHRASE)
                        .expect("create archive");
                let unlocked = archive.unlock(PASSPHRASE).expect("unlock");
                let index =
                    ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
                        .await
                        .expect("open index");
                for e in fixture_entries() {
                    index.insert_entry(&e, 1).await.expect("insert entry");
                }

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

    fn agent(&self, token: &str, path: &str) -> (StatusCode, Value, String) {
        self.get(
            &self.session_url,
            path,
            Some(format!("AhSessionToken {token}")),
        )
    }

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
// The agent-session archive is reachable through the governed path: a no-grant
// session gets nothing, a granted session gets the entry with its session and
// preceding-action link; the read is masked, budgeted and audited.
// ===========================================================================

#[test]
fn agent_session_archive_is_reachable_under_grant_masking_and_audit() {
    let daemon = Daemon::start(granted_policy());
    let search =
        format!("/api/v1/history/screen-activity/search?mode=agent-session&q={SENTINEL_WORD}");

    // No grant: nothing, and no leak of the sentinel or the secret.
    let ungranted = daemon.token(&[]);
    let (status, body, text) = daemon.agent(&ungranted, &search);
    assert_eq!(status, StatusCode::FORBIDDEN, "no-grant: {text}");
    assert_eq!(problem(&body), Some("data-source-not-granted"), "{text}");
    assert!(
        !text.contains(SENTINEL_WORD),
        "no-grant leaked the entry: {text}"
    );
    assert!(!text.contains(SECRET), "no-grant leaked the secret: {text}");

    // Granted: the agent-session entry comes back, tagged with its session and
    // its preceding-action link (the timeline's cause-and-effect).
    let granted = daemon.token(&[SCREEN_ACTIVITY_SOURCE]);
    let (status, body, text) = daemon.agent(&granted, &search);
    assert_eq!(status, StatusCode::OK, "granted: {text}");
    assert_eq!(body["mode"], "agent-session", "{text}");
    assert_eq!(
        entry_ids(&body),
        ["e-sentinel"],
        "granted positive control: {text}"
    );
    assert_eq!(body["entries"][0]["session"], SESSION_ID, "{text}");
    assert_eq!(
        body["entries"][0]["precedingAction"], SENTINEL_ACTION,
        "the entry carries the preceding-action link through the governed path: {text}"
    );

    // Masking: the secret is replaced by a typed placeholder, never quoted.
    assert!(!text.contains(SECRET), "the read leaked the secret: {text}");
    assert!(
        body["entries"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("[masked: github-token")),
        "the secret is masked in place: {text}"
    );

    // Audit + budget: the read is recorded with the charge, holding neither
    // the query nor the content, and attributed to the agent session.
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
    // The action id is review metadata, not captured content, but it is also
    // not written into the data-source audit detail.
    assert!(
        !read.to_string().contains(SENTINEL_ACTION),
        "audit detail holds no action id"
    );
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS18 agent-session fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds18-fixture".to_string()),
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
