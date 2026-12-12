// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS7 end-to-end tests: a data source's agent-facing policy and its
//! composition with the session's LLM account
//! (`specs/Sensitive-Data-Sources.md` § "Session availability" and § "Data
//! sources, grants and routing as implemented (SDS7)").
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database) is served on loopback TCP and driven with plain HTTP
//! requests carrying real session capability tokens. The sessions are real
//! rows in the daemon database, with their account affinity written through
//! the same `ah_local_db::SessionStore` methods the launcher and the proxy's
//! switcher use; the switch and fork assertions go through those methods too,
//! so what is refused here is refused for every caller of the row.
//!
//! Mock justification: the history master key comes from `FixedKeys`, a key
//! source holding a constant key, instead of the production loader, because
//! the loader would read or create a key in this host's real OS credential
//! store (it is tested on its own in `ah_local_db::chat_history_keys`). Every
//! account, token and transcript here is an invented fixture.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_config_types::data_sources::{
    AgentAccess, DataAccessPolicy, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE,
    SourceAgentPolicy,
};
use ah_domain_types::{
    AccountLineageReason, AgentChoice, AgentSoftware, AgentSoftwareBuild, DataSourceGovernance,
    SessionAccountAffinity,
};
use ah_local_db::{
    ChatHistoryKeySource, ChatHistoryResult, ChatRole, ChatTurn, CodingSessionIndexInput,
    EncryptedChatHistoryStore, SymmetricKey, TenantContext, fork_sessions::ShortLivedForkDetails,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{
    Server, ServerConfig, data_auth::UiAuth, data_auth::UiCredentialKind,
    dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
};
use reqwest::{StatusCode, header};
use serde_json::Value;
use tokio::task::JoinHandle;

/// The invented transcript content an authorized read returns and a refused
/// read must not.
const SENTINEL: &str = "SDS7 sentinel the governed archive is a slate heron";
const HISTORY_SESSION_ID: &str = "coding-sds7-fixture";
/// The account the restricted source allows.
const ACCOUNT_A: &str = "fixture-account-a";
/// An account the repository policy permits but the source does not.
const ACCOUNT_B: &str = "fixture-account-b";

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x7D; 32]))
    }
}

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    db: Arc<ah_local_db::Database>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn transcript_url(&self) -> String {
        format!(
            "{}/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}",
            self.base
        )
    }

    fn rows(&self) -> ah_local_db::SessionStore {
        ah_local_db::SessionStore::for_database(&self.db, &TenantContext::default())
    }

    /// A live session whose row is bound to `bound` (on Anthropic) under a
    /// repository policy permitting both fixture accounts, or unbound.
    async fn session(&self, bound: Option<&str>) -> String {
        let id = self
            .session_store
            .create_session(&sample_task_request())
            .await
            .expect("create session")
            .pop()
            .expect("session id");
        let mut affinity = SessionAccountAffinity {
            effective_allowed_providers: Some(vec!["anthropic".to_string()]),
            effective_allowed_accounts: Some(vec![
                format!("claude:{ACCOUNT_A}"),
                format!("claude:{ACCOUNT_B}"),
            ]),
            history_exposed_repositories: vec!["repo-fixture".to_string()],
            ..Default::default()
        };
        if let Some(account) = bound {
            affinity.bind(
                account,
                Some("anthropic".to_string()),
                AccountLineageReason::Initial,
                1_000,
            );
        }
        assert!(
            self.rows().record_account_affinity(&id, &affinity).await.expect("affinity"),
            "the session has a durable row"
        );
        id
    }

    /// A capability token for `session` listing both history sources (the
    /// unified history endpoint serves both).
    fn token(&self, session: &str) -> String {
        self.sdk_tokens
            .mint_session_capability_token(
                session,
                &[
                    LLM_CHAT_HISTORY_SOURCE.to_string(),
                    SESSION_HISTORY_SOURCE.to_string(),
                ],
            )
            .expect("mint session token")
    }

    async fn read_transcript(&self, session: &str) -> (StatusCode, String, Option<String>) {
        let response = reqwest::Client::new()
            .get(self.transcript_url())
            .header(
                header::AUTHORIZATION,
                format!("AhSessionToken {}", self.token(session)),
            )
            .send()
            .await
            .expect("request");
        let status = response.status();
        let body = response.text().await.expect("body");
        let problem = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|json| json["type"].as_str().map(str::to_string));
        (status, body, problem)
    }

    /// The data-source read records, newest first, through the audit route.
    async fn audited_reads(&self) -> Vec<Value> {
        let token = self.ui_auth.mint(UiCredentialKind::GuiToken).expect("GUI token");
        let response = reqwest::Client::new()
            .get(format!(
                "{}/api/v1/audit/data-sources?verify=true&limit=1000",
                self.base
            ))
            .header(header::AUTHORIZATION, format!("AhUiToken {token}"))
            .send()
            .await
            .expect("audit request");
        assert_eq!(response.status(), StatusCode::OK);
        let json: Value = response.json().await.expect("audit json");
        assert_eq!(json["chain"]["verified"], true, "the audit chain verifies");
        json["records"]
            .as_array()
            .expect("records")
            .iter()
            .filter(|record| record["verb"] == "data-source.read")
            .cloned()
            .collect()
    }
}

/// The policy of these tests: both history sources offered to agents, and
/// `llm-chat-history` restricted to account A (`allowed-accounts =
/// ["claude:fixture-account-a"]`). `session-history` overrides make a test's
/// own variation.
fn restricted_policy(session_history: SourceAgentPolicy) -> DataAccessPolicy {
    DataAccessPolicy::default()
        .with_agent_policy(
            LLM_CHAT_HISTORY_SOURCE,
            SourceAgentPolicy {
                agent_access: AgentAccess::Granted,
                allowed_providers: None,
                allowed_accounts: Some(vec![format!("claude:{ACCOUNT_A}")]),
            },
        )
        .with_agent_policy(SESSION_HISTORY_SOURCE, session_history)
}

async fn start_server(policy: DataAccessPolicy) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        data_access_policy: policy,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = Arc::new(FixedKeys);
    let store = EncryptedChatHistoryStore::open_with_key_source(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await
    .expect("open history store");
    store
        .index_coding_session(&CodingSessionIndexInput {
            session_id: HISTORY_SESSION_ID.to_string(),
            task_id: Some("task-sds7-fixture".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "SDS7 fixture session".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-22T08:00:00Z".to_string(),
            updated_at: "2026-10-22T08:01:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: SENTINEL.to_string(),
                created_at: Some("2026-10-22T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("index the fixture transcript");

    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let db = Arc::clone(&state.db);
    let session_store = Arc::clone(&state.session_store);
    let index_state = state.clone();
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
    // The session index opens in the background as the server starts, and a
    // data read before it is ready is answered `503` ("the session index is
    // still opening") by design (specs/Encrypted-Chat-History-Database.md,
    // "The migration never blocks the server", step 1). These tests are about
    // the reads, so they start once the store is ready.
    ah_rest_server::session_index::index_store_when_ready(&index_state, Duration::from_secs(60))
        .await
        .expect("the session index opens");

    RunningServer {
        base,
        ui_auth,
        sdk_tokens,
        db,
        session_store,
        handle,
        _temp: temp,
    }
}

fn assert_refused(
    label: &str,
    (status, body, problem): &(StatusCode, String, Option<String>),
    expected_problem: &str,
) {
    assert_eq!(*status, StatusCode::FORBIDDEN, "{label}: status ({body})");
    assert_eq!(
        problem.as_deref(),
        Some(format!("https://docs.example.com/errors/{expected_problem}").as_str()),
        "{label}: problem type ({body})"
    );
    assert!(!body.contains(SENTINEL), "{label}: the transcript leaked");
}

fn is_data_source_policy(error: &ah_local_db::Error) -> bool {
    matches!(error, ah_local_db::Error::DataSourcePolicy(_))
}

/// The milestone's verification test. A session whose repository policy
/// permits accounts {A, B} and which is bound to A reads a source allowed
/// only for {A}: the read is served, the source joins the session's governing
/// set, a switch to B is then refused (by the session row, for every
/// switcher), a binding to B is refused too, and a fork inherits the
/// governing set, so it is pinned to {A} as well.
///
/// Negative control: an identical session that never reads the source
/// switches to B.
#[tokio::test]
async fn test_reading_restricted_source_pins_session_accounts() {
    let server = start_server(restricted_policy(SourceAgentPolicy::granted())).await;
    let rows = server.rows();
    let reader = server.session(Some(ACCOUNT_A)).await;
    let control = server.session(Some(ACCOUNT_A)).await;

    let (status, body, _) = server.read_transcript(&reader).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(SENTINEL), "the transcript is served");

    let record = rows.get(&reader).await.expect("row").expect("reader row");
    assert_eq!(
        record.governing_data_sources,
        vec![
            DataSourceGovernance {
                source: LLM_CHAT_HISTORY_SOURCE.to_string(),
                allowed_providers: None,
                allowed_accounts: Some(vec![format!("claude:{ACCOUNT_A}")]),
            },
            DataSourceGovernance::unrestricted(SESSION_HISTORY_SOURCE),
        ],
        "both sources the endpoint served joined the governing set"
    );
    let affinity = record.account_affinity();
    assert!(affinity.permits(ACCOUNT_A, Some("anthropic")));
    assert!(!affinity.permits(ACCOUNT_B, Some("anthropic")));

    // A switch to B is refused and changes nothing.
    let refused = rows
        .record_account_switch(
            &reader,
            ACCOUNT_B,
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            2_000,
        )
        .await
        .expect_err("the governing set refuses B");
    assert!(is_data_source_policy(&refused), "{refused}");
    assert!(refused.to_string().contains("disjoint-data-source-policy"));
    let after = rows.get(&reader).await.expect("row").expect("reader row");
    assert_eq!(after.associated_account.as_deref(), Some(ACCOUNT_A));
    assert_eq!(after.account_lineage.len(), 1, "no switch was recorded");

    // A whole-affinity write binding B is refused too, and a stale affinity
    // (read before the source joined) cannot drop the governing set.
    let mut stale = SessionAccountAffinity {
        effective_allowed_accounts: affinity.effective_allowed_accounts.clone(),
        effective_allowed_providers: affinity.effective_allowed_providers.clone(),
        history_exposed_repositories: affinity.history_exposed_repositories.clone(),
        ..Default::default()
    };
    stale.bind(
        ACCOUNT_B,
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        3_000,
    );
    let refused = rows.record_account_affinity(&reader, &stale).await.expect_err("B");
    assert!(is_data_source_policy(&refused), "{refused}");
    let mut stale_a = stale.clone();
    stale_a.associated_account = Some(ACCOUNT_A.to_string());
    assert!(rows.record_account_affinity(&reader, &stale_a).await.expect("A"));
    assert_eq!(
        rows.get(&reader).await.expect("row").expect("row").governing_data_sources.len(),
        2,
        "the governing set only grows"
    );

    // A fork inherits the governing set: it is pinned to {A}.
    let parent = rows.get(&reader).await.expect("row").expect("reader row");
    let fork = ah_local_db::fork_sessions::short_lived_fork_record(
        &parent,
        "sds7-fork-of-reader",
        "2026-10-22T09:00:00Z",
        &ShortLivedForkDetails {
            mechanism: "claude_resume_fork_session".to_string(),
            native_session_id: None,
            proxy_session_key: None,
        },
    );
    rows.insert(&fork).await.expect("insert the fork");
    let fork = rows.get("sds7-fork-of-reader").await.expect("row").expect("fork row");
    assert_eq!(fork.governing_data_sources, parent.governing_data_sources);
    assert_eq!(fork.associated_account.as_deref(), Some(ACCOUNT_A));
    let fork_affinity = fork.account_affinity();
    assert!(fork_affinity.permits(ACCOUNT_A, Some("anthropic")));
    assert!(!fork_affinity.permits(ACCOUNT_B, Some("anthropic")));
    let refused = rows
        .record_account_switch(
            "sds7-fork-of-reader",
            ACCOUNT_B,
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            4_000,
        )
        .await
        .expect_err("the fork is pinned too");
    assert!(is_data_source_policy(&refused), "{refused}");

    // Negative control: the session that read nothing switches to B.
    let previous = rows
        .record_account_switch(
            &control,
            ACCOUNT_B,
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            2_000,
        )
        .await
        .expect("an unread session switches");
    assert_eq!(previous.as_deref(), Some(ACCOUNT_A));
    let control_row = rows.get(&control).await.expect("row").expect("control row");
    assert_eq!(control_row.associated_account.as_deref(), Some(ACCOUNT_B));
    assert!(control_row.governing_data_sources.is_empty());

    // The served read is audited, naming the agent session.
    let reads = server.audited_reads().await;
    let allowed: Vec<&Value> = reads.iter().filter(|r| r["decision"] == "allow").collect();
    assert_eq!(allowed.len(), 1, "{reads:?}");
    assert_eq!(
        allowed[0]["detail"]["principal"]["sessionId"],
        reader.as_str()
    );
}

/// A session bound to an account outside the source's allowed set, and one
/// with no bound account at all, are refused with `disjoint-data-source-policy`
/// before any content is served; the refusals are audited and the governing
/// set is unchanged. An unrestricted source admits the same session (the
/// negative control).
#[tokio::test]
async fn test_a_session_outside_the_sources_accounts_fails_closed() {
    let server = start_server(restricted_policy(SourceAgentPolicy::granted())).await;
    let rows = server.rows();
    let outside = server.session(Some(ACCOUNT_B)).await;
    let unbound = server.session(None).await;

    for (label, session) in [("bound to B", &outside), ("unbound", &unbound)] {
        let response = server.read_transcript(session).await;
        assert_refused(label, &response, "disjoint-data-source-policy");
        let row = rows.get(session).await.expect("row").expect("row");
        assert!(row.governing_data_sources.is_empty(), "{label}");
    }
    let reads = server.audited_reads().await;
    let refused: Vec<&Value> = reads
        .iter()
        .filter(|record| record["decision"] == "deny")
        .filter(|record| record["reason"] == "disjoint-data-source-policy")
        .collect();
    assert_eq!(refused.len(), 2, "both refusals are audited: {reads:?}");
    assert!(
        !serde_json::to_string(&reads).expect("json").contains(SENTINEL),
        "the audit holds no content"
    );

    // Negative control: without the account restriction the same session
    // reads (and so the refusal above is the governance, not the session).
    let open = start_server(
        DataAccessPolicy::default()
            .with_agent_policy(LLM_CHAT_HISTORY_SOURCE, SourceAgentPolicy::granted())
            .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted()),
    )
    .await;
    let outside = open.session(Some(ACCOUNT_B)).await;
    let (status, body, _) = open.read_transcript(&outside).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(SENTINEL));
}

/// `agent-access = "never"` (the default) refuses a session whose token
/// lists the source: the configuration, not the grant alone, offers a source
/// to agents (`specs/Sensitive-Data-Sources.md` § "Session availability",
/// condition 2). The refusal is audited and nothing joins the governing set.
#[tokio::test]
async fn test_agent_access_never_refuses_a_granted_token() {
    let never = SourceAgentPolicy {
        agent_access: AgentAccess::Never,
        ..SourceAgentPolicy::default()
    };
    let server = start_server(restricted_policy(never)).await;
    let session = server.session(Some(ACCOUNT_A)).await;
    let response = server.read_transcript(&session).await;
    assert_refused("never", &response, "data-source-not-granted");
    assert!(
        response.1.contains(SESSION_HISTORY_SOURCE),
        "the refusal names the source: {}",
        response.1
    );
    let row = server.rows().get(&session).await.expect("row").expect("row");
    assert!(row.governing_data_sources.is_empty());
    let reads = server.audited_reads().await;
    assert!(
        reads
            .iter()
            .any(|record| record["decision"] == "deny" && record["reason"] == "agent-access-never"),
        "{reads:?}"
    );

    // The default policy offers nothing either.
    let default = start_server(DataAccessPolicy::default()).await;
    let session = default.session(Some(ACCOUNT_A)).await;
    let response = default.read_transcript(&session).await;
    assert_refused("default", &response, "data-source-not-granted");
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS7 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds7-fixture-branch".to_string()),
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
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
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
        labels: HashMap::new(),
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
