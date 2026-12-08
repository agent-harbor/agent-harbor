// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS8 end-to-end tests of the history conversation model's REST delivery
//! (`/api/v1/history/*` and the live chat tools), against a real daemon:
//! `Server::with_state` over `DefaultServerDependencies` and a real SQLite
//! database, served on loopback TCP with its token-only session listener,
//! and driven with plain HTTP requests carrying real session capability
//! tokens and GUI tokens (`specs/Sensitive-Data-Sources.md` § "History
//! conversation model and delivery as implemented (SDS8)").
//!
//! Mock justification: the history master key comes from `FixedKeys`, a key
//! source holding a constant key, instead of the production loader, because
//! the loader would read or create a key in this host's real OS credential
//! store (it is tested on its own in `ah_local_db::chat_history_keys`). Every
//! account, token, secret and transcript here is an invented fixture.

use std::{sync::Arc, time::Duration};

use ah_config_types::data_sources::{
    AgentAccess, DataAccessPolicy, LLM_CHAT_HISTORY_SOURCE, ReadBudget, SESSION_HISTORY_SOURCE,
    SourceAccessPolicy, SourceAgentPolicy,
};
use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
use ah_local_db::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryKeySource, ChatHistoryResult, ChatOrigin,
    ChatRole, ChatSurface, ChatTurn, CodingSessionIndexInput, EncryptedChatHistoryStore,
    SymmetricKey, TenantContext, UpsertChatSessionRequest,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{
    Server, ServerConfig, data_auth::UiAuth, data_auth::UiCredentialKind,
    dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The sentinel conversation an authorized search finds.
const SENTINEL: &str = "SDS8 sentinel the archived kestrel sings at dusk";
const CHAT_ID: &str = "chatgpt:fixture.user@example.invalid:c-sds8";
const CODING_ID: &str = "coding-sds8-fixture";
const ACCOUNT: &str = "fixture.user@example.invalid";
/// An invented credential the masking must catch (a GitHub token shape).
const SECRET: &str = "ghp_Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";
/// A live team-chat room and a message in it that mentions the search word.
const LIVE_ROOM: &str = "C-SDS8-LIVE";
const LIVE_MESSAGE: &str = "live channel note: the kestrel nest is on the east ridge";
const ALLOWED_ACCOUNT: &str = "fixture-account-a";
const OTHER_ACCOUNT: &str = "fixture-account-b";

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x8E; 32]))
    }
}

struct RunningServer {
    base: String,
    session_base: String,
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

struct Answer {
    status: StatusCode,
    body: Value,
    text: String,
}

impl Answer {
    fn problem(&self) -> Option<&str> {
        self.body["type"].as_str().and_then(|kind| kind.rsplit('/').next())
    }
}

impl RunningServer {
    /// One team-chat message in the live buffer (`channel_messages`), as a
    /// bot's dispatcher records it.
    async fn seed_live_message(&self) {
        ah_local_db::ChannelMessageStore::for_database(&self.db, &TenantContext::default())
            .insert(&ah_local_db::ChannelMessageRecord {
                id: 0,
                channel_type: "slack".to_string(),
                conversation_id: LIVE_ROOM.to_string(),
                external_message_id: Some("live-1".to_string()),
                timestamp: 1_792_900_000,
                direction: ah_local_db::ChannelMessageDirection::Inbound,
                sender: "fixture-teammate".to_string(),
                content: LIVE_MESSAGE.to_string(),
                session_id: None,
                created_at: "2026-10-24T09:00:00Z".to_string(),
            })
            .await
            .expect("seed the live buffer");
    }

    fn rows(&self) -> ah_local_db::SessionStore {
        ah_local_db::SessionStore::for_database(&self.db, &TenantContext::default())
    }

    /// A live session, bound to `bound` on Anthropic, or unbound.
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
                format!("claude:{ALLOWED_ACCOUNT}"),
                format!("claude:{OTHER_ACCOUNT}"),
            ]),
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
        assert!(self.rows().record_account_affinity(&id, &affinity).await.expect("affinity"));
        id
    }

    fn token(&self, session: &str, sources: &[&str]) -> String {
        self.sdk_tokens
            .mint_session_capability_token(
                session,
                &sources.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
            )
            .expect("mint session token")
    }

    async fn request(
        &self,
        base: &str,
        path: &str,
        auth: Option<String>,
        body: Option<Value>,
    ) -> Answer {
        let http = reqwest::Client::new();
        let url = format!("{base}{path}");
        let mut request = match body {
            Some(body) => http.post(url).json(&body),
            None => http.get(url),
        };
        if let Some(auth) = auth {
            request = request.header(header::AUTHORIZATION, auth);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("body");
        Answer {
            status,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        }
    }

    /// `GET path` on the session listener with `token`.
    async fn agent(&self, token: &str, path: &str) -> Answer {
        self.request(
            &self.session_base,
            path,
            Some(format!("AhSessionToken {token}")),
            None,
        )
        .await
    }

    async fn ui(&self, path: &str) -> Answer {
        let token = self.ui_auth.mint(UiCredentialKind::GuiToken).expect("GUI token");
        self.request(&self.base, path, Some(format!("AhUiToken {token}")), None).await
    }

    /// The data-source read records of the audit log, oldest first.
    async fn reads(&self) -> Vec<Value> {
        let answer = self.ui("/api/v1/audit/data-sources?verify=true&limit=1000").await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
        assert_eq!(
            answer.body["chain"]["verified"], true,
            "the audit chain verifies"
        );
        let mut reads: Vec<Value> = answer.body["records"]
            .as_array()
            .expect("records")
            .iter()
            .filter(|record| record["verb"] == "data-source.read")
            .cloned()
            .collect();
        reads.reverse();
        reads
    }

    async fn governing_sources(&self, session: &str) -> Vec<String> {
        self.rows()
            .account_affinity(session)
            .await
            .expect("affinity")
            .expect("row")
            .governing_data_sources
            .into_iter()
            .map(|governance| governance.source)
            .collect()
    }
}

fn granted() -> DataAccessPolicy {
    DataAccessPolicy::default()
        .with_agent_policy(LLM_CHAT_HISTORY_SOURCE, SourceAgentPolicy::granted())
        .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted())
}

async fn start_server(policy: DataAccessPolicy) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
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
    let mut extra_metadata = std::collections::BTreeMap::new();
    extra_metadata.insert("account_email".to_string(), ACCOUNT.to_string());
    store
        .upsert_session(&UpsertChatSessionRequest {
            session_id: CHAT_ID.to_string(),
            provider: "chatgpt".to_string(),
            profile_name: "fixture-profile".to_string(),
            provider_conversation_id: Some("c-sds8".to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            created_at: "2026-10-24T08:00:00Z".to_string(),
            updated_at: "2026-10-24T08:05:00Z".to_string(),
            payload: ChatConversationPayload {
                title: "Kestrel field notes".to_string(),
                provider_url: Some("https://chat.example.invalid/c/c-sds8".to_string()),
                model: None,
                turns: (0..6)
                    .map(|i| ChatTurn {
                        turn_index: i,
                        role: if i % 2 == 0 {
                            ChatRole::User
                        } else {
                            ChatRole::Assistant
                        },
                        content: match i {
                            0 => SENTINEL.to_string(),
                            1 => format!("noted; the field token is {SECRET} for the kestrel log"),
                            n => format!("kestrel follow-up number {n}"),
                        },
                        created_at: Some(format!("2026-10-24T08:0{i}:00Z")),
                        model: None,
                        citations: Vec::new(),
                    })
                    .collect(),
                extra_metadata,
            },
            source: None,
            // A backfill provider's chat carries its account
            // (`specs/Chat-History-Sync-State.md` §4.4 invariant 1); the id is
            // invented, the label is the partition's account.
            account: Some(ah_local_db::ChatSessionAccount {
                account_key: "id:user-SDS8fixtureAccount000001".to_string(),
                label: Some(ACCOUNT.to_string()),
            }),
        })
        .await
        .expect("seed the chat");
    store
        .index_coding_session(&CodingSessionIndexInput {
            session_id: CODING_ID.to_string(),
            task_id: Some("task-sds8".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "Kestrel renderer fix".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-23T08:00:00Z".to_string(),
            updated_at: "2026-10-23T09:00:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: "the kestrel renderer flickers".to_string(),
                created_at: Some("2026-10-23T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("seed the coding session");

    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let db = Arc::clone(&state.db);
    let session_store = Arc::clone(&state.session_store);
    let index_state = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("session listener");
    let session_base = format!("http://{}", listener.local_addr().expect("addr"));
    let bound = bound.with_session_listener(listener);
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
        session_base,
        ui_auth,
        sdk_tokens,
        db,
        session_store,
        handle,
        _temp: temp,
    }
}

fn hit_ids(answer: &Answer) -> Vec<String> {
    answer.body["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits: {}", answer.text))
        .iter()
        .map(|hit| hit["conversation"]["id"].as_str().expect("id").to_string())
        .collect()
}

/// A granted session searches both sources through the session listener,
/// reads a transcript and a thread, and every read joins its governing set
/// and is audited; the content is masked.
#[tokio::test]
async fn a_granted_session_reads_both_sources_masked_audited_and_governed() {
    let server = start_server(granted()).await;
    let session = server.session(None).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);
    assert!(server.governing_sources(&session).await.is_empty());

    let sources = server.agent(&token, "/api/v1/history/sources").await;
    assert_eq!(sources.status, StatusCode::OK, "{}", sources.text);
    assert_eq!(
        sources.body["sources"][0]["source"],
        LLM_CHAT_HISTORY_SOURCE
    );
    assert_eq!(
        sources.body["sources"][0]["partitions"][0]["partition"],
        format!("chatgpt:{ACCOUNT}")
    );
    assert_eq!(sources.body["sources"][1]["source"], SESSION_HISTORY_SOURCE);
    // First access joins the session's governing set.
    let mut governed = server.governing_sources(&session).await;
    governed.sort();
    assert_eq!(governed, [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);

    let search = server.agent(&token, "/api/v1/history/search?q=kestrel").await;
    assert_eq!(search.status, StatusCode::OK, "{}", search.text);
    let ids = hit_ids(&search);
    assert!(
        ids.contains(&CHAT_ID.to_string()) && ids.contains(&CODING_ID.to_string()),
        "{ids:?}"
    );
    assert!(
        !search.text.contains(SECRET),
        "the search leaked the secret: {}",
        search.text
    );

    let sentinel = server
        .agent(
            &token,
            "/api/v1/history/search?q=%22archived+kestrel+sings%22",
        )
        .await;
    assert_eq!(hit_ids(&sentinel), [CHAT_ID]);
    assert_eq!(sentinel.body["hits"][0]["matchedMessage"], "0");
    // Masking and search: the secret can be neither found nor quoted.
    let probe = server.agent(&token, &format!("/api/v1/history/search?q={SECRET}")).await;
    assert_eq!(probe.status, StatusCode::OK, "{}", probe.text);
    assert!(
        hit_ids(&probe).is_empty(),
        "the masked secret was found: {}",
        probe.text
    );
    let token_word = server.agent(&token, "/api/v1/history/search?q=%22field+token%22").await;
    assert_eq!(hit_ids(&token_word), [CHAT_ID]);
    assert!(
        token_word.text.contains("[masked: github-token"),
        "{}",
        token_word.text
    );
    assert!(!token_word.text.contains(SECRET));

    let path = format!(
        "/api/v1/history/conversations/{}",
        CHAT_ID.replace('@', "%40")
    );
    let transcript = server.agent(&token, &path).await;
    assert_eq!(transcript.status, StatusCode::OK, "{}", transcript.text);
    assert_eq!(transcript.body["messages"][0]["message"]["body"], SENTINEL);
    assert!(
        !transcript.text.contains(SECRET),
        "the transcript leaked the secret"
    );
    assert!(transcript.text.contains("[masked: github-token"));

    let thread = server.agent(&token, &format!("{path}/thread?message=3&before=1&after=1")).await;
    assert_eq!(thread.status, StatusCode::OK, "{}", thread.text);
    let thread_ids: Vec<&str> = thread.body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["message"]["platform_message_id"].as_str().expect("id"))
        .collect();
    assert_eq!(thread_ids, ["2", "3", "4"]);
    assert_eq!(thread.body["moreBefore"], true);
    assert_eq!(thread.body["moreAfter"], true);
    // Thread bounds over the cap are clamped.
    let wide = server
        .agent(
            &token,
            &format!("{path}/thread?message=3&before=999&after=999"),
        )
        .await;
    assert_eq!(wide.body["bounds"], json!({"before": 50, "after": 50}));
    assert_eq!(wide.body["messages"].as_array().map(Vec::len), Some(6));
    let missing = server.agent(&token, &format!("{path}/thread")).await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST, "{}", missing.text);
    let unknown_anchor = server.agent(&token, &format!("{path}/thread?message=99")).await;
    assert_eq!(
        unknown_anchor.status,
        StatusCode::NOT_FOUND,
        "{}",
        unknown_anchor.text
    );

    let reads = server.reads().await;
    let resources: Vec<&str> = reads.iter().filter_map(|r| r["resource"].as_str()).collect();
    for expected in [
        "history/sources",
        "history/search",
        "history/conversations/",
    ] {
        assert!(
            resources.iter().any(|r| r.starts_with(expected)),
            "{expected}: {resources:?}"
        );
    }
    let search_read = reads
        .iter()
        .find(|r| r["resource"] == "history/search" && r["decision"] == "allow")
        .expect("an audited search");
    let detail = &search_read["detail"];
    assert_eq!(detail["principal"]["kind"], "agent-session");
    assert_eq!(detail["search"], true);
    assert!(
        !search_read.to_string().contains("kestrel"),
        "the audit holds no query or content"
    );

    // An invalid query is a 400 before anything is read.
    let invalid = server.agent(&token, "/api/v1/history/search?q=%28%29").await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST, "{}", invalid.text);
    let bad_source = server
        .agent(
            &token,
            "/api/v1/history/search?q=kestrel&source=not-a-source",
        )
        .await;
    assert_eq!(
        bad_source.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_source.text
    );
    // SDS9: `email` is a history source now, which this token does not list.
    let ungranted = server.agent(&token, "/api/v1/history/search?q=kestrel&source=email").await;
    assert_eq!(
        ungranted.status,
        StatusCode::FORBIDDEN,
        "{}",
        ungranted.text
    );
    assert!(
        ungranted.text.contains("data-source-not-granted"),
        "{}",
        ungranted.text
    );
}

/// A narrowed grant excludes a source: a token listing only
/// `llm-chat-history` searches only it, cannot ask for `session-history`
/// (`403`), cannot read its conversations by id (`404`), and lists only its
/// own source. A token with no history source gets `403` everywhere.
#[tokio::test]
async fn a_narrowed_grant_excludes_a_source_and_no_grant_is_refused() {
    let server = start_server(granted()).await;
    let session = server.session(None).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE]);

    let search = server.agent(&token, "/api/v1/history/search?q=kestrel").await;
    assert_eq!(search.status, StatusCode::OK, "{}", search.text);
    assert_eq!(hit_ids(&search), [CHAT_ID]);
    assert_eq!(search.body["sources"], json!([LLM_CHAT_HISTORY_SOURCE]));
    let explicit = server
        .agent(
            &token,
            "/api/v1/history/search?q=kestrel&source=session-history",
        )
        .await;
    assert_eq!(explicit.status, StatusCode::FORBIDDEN, "{}", explicit.text);
    assert_eq!(explicit.problem(), Some("data-source-not-granted"));
    let by_id = server
        .agent(
            &token,
            &format!("/api/v1/history/conversations/{CODING_ID}"),
        )
        .await;
    assert_eq!(by_id.status, StatusCode::NOT_FOUND, "{}", by_id.text);
    assert!(!by_id.text.contains("renderer"));
    let sources = server.agent(&token, "/api/v1/history/sources").await;
    assert_eq!(
        sources.body["sources"].as_array().map(Vec::len),
        Some(1),
        "{}",
        sources.text
    );
    assert_eq!(
        server.governing_sources(&session).await,
        [LLM_CHAT_HISTORY_SOURCE]
    );

    let ungranted = server.session(None).await;
    let token = server.token(&ungranted, &[]);
    for path in [
        "/api/v1/history/sources",
        "/api/v1/history/search?q=kestrel",
        "/api/v1/history/conversations",
        &format!("/api/v1/history/conversations/{CODING_ID}"),
    ] {
        let answer = server.agent(&token, path).await;
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{path}: {}",
            answer.text
        );
        assert_eq!(answer.problem(), Some("data-source-not-granted"), "{path}");
        assert!(!answer.text.contains("kestrel"), "{path}");
    }
    assert!(server.governing_sources(&ungranted).await.is_empty());
    // The other ways in are closed too: no credential, a UI token on the
    // session listener.
    let anonymous = server
        .request(&server.base, "/api/v1/history/search?q=kestrel", None, None)
        .await;
    assert_eq!(
        anonymous.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        anonymous.text
    );
    let ui_token = server.ui_auth.mint(UiCredentialKind::GuiToken).expect("GUI token");
    let ui_on_listener = server
        .request(
            &server.session_base,
            "/api/v1/history/search?q=kestrel",
            Some(format!("AhUiToken {ui_token}")),
            None,
        )
        .await;
    assert_eq!(
        ui_on_listener.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        ui_on_listener.text
    );
}

/// Governance: a source offered with `agent-access = "never"` refuses a
/// token that lists it, and a source restricted to an account refuses a
/// session on another one; both audited, nothing joins the governing set.
#[tokio::test]
async fn governance_refuses_unoffered_and_disjoint_reads() {
    let never = DataAccessPolicy::default().with_agent_policy(
        LLM_CHAT_HISTORY_SOURCE,
        SourceAgentPolicy {
            agent_access: AgentAccess::Never,
            ..SourceAgentPolicy::default()
        },
    );
    let server = start_server(never).await;
    let session = server.session(None).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE]);
    let answer = server.agent(&token, "/api/v1/history/search?q=kestrel").await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.text);
    assert_eq!(answer.problem(), Some("data-source-not-granted"));
    assert!(server.governing_sources(&session).await.is_empty());
    assert!(
        server.reads().await.iter().any(|r| r["reason"] == "agent-access-never"),
        "the refusal is audited"
    );
    drop(server);

    let restricted = DataAccessPolicy::default()
        .with_agent_policy(
            LLM_CHAT_HISTORY_SOURCE,
            SourceAgentPolicy {
                agent_access: AgentAccess::Granted,
                allowed_providers: None,
                allowed_accounts: Some(vec![format!("claude:{ALLOWED_ACCOUNT}")]),
            },
        )
        .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted());
    let server = start_server(restricted).await;
    let outside = server.session(Some(OTHER_ACCOUNT)).await;
    let token = server.token(&outside, &[LLM_CHAT_HISTORY_SOURCE]);
    let answer = server.agent(&token, "/api/v1/history/search?q=kestrel").await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.text);
    assert_eq!(answer.problem(), Some("disjoint-data-source-policy"));
    assert!(!answer.text.contains(SENTINEL));
    assert!(server.governing_sources(&outside).await.is_empty());
    let inside = server.session(Some(ALLOWED_ACCOUNT)).await;
    let token = server.token(&inside, &[LLM_CHAT_HISTORY_SOURCE]);
    let answer = server.agent(&token, "/api/v1/history/search?q=kestrel").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    assert_eq!(
        server.governing_sources(&inside).await,
        [LLM_CHAT_HISTORY_SOURCE]
    );
}

/// Budget exhaustion through the history: a budget of two transcripts
/// serves two and refuses the third with `429 read-budget-exhausted` (an
/// agent never steps up); search snippets have their own budget.
#[tokio::test]
async fn the_read_budget_is_spent_through_the_history() {
    let budget = SourceAccessPolicy {
        read_budget: ReadBudget {
            sessions_per_hour: 2,
            snippets_per_hour: 3,
            bytes_per_hour: 4 * 1024 * 1024,
        },
        ..SourceAccessPolicy::default()
    };
    let policy = granted().with_source(LLM_CHAT_HISTORY_SOURCE, budget);
    let server = start_server(policy).await;
    let session = server.session(None).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE]);
    let path = format!(
        "/api/v1/history/conversations/{}",
        CHAT_ID.replace('@', "%40")
    );
    for attempt in 0..2 {
        let answer = server.agent(&token, &path).await;
        assert_eq!(
            answer.status,
            StatusCode::OK,
            "read {attempt}: {}",
            answer.text
        );
    }
    let refused = server.agent(&token, &path).await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text
    );
    assert_eq!(refused.problem(), Some("read-budget-exhausted"));
    assert!(!refused.text.contains(SENTINEL));
    let thread = server.agent(&token, &format!("{path}/thread?message=0")).await;
    assert_eq!(
        thread.status,
        StatusCode::TOO_MANY_REQUESTS,
        "a thread is a transcript read"
    );

    // Snippets: one hit per search, three allowed.
    for attempt in 0..3 {
        let answer = server.agent(&token, "/api/v1/history/search?q=sentinel").await;
        assert_eq!(
            answer.status,
            StatusCode::OK,
            "search {attempt}: {}",
            answer.text
        );
        assert_eq!(hit_ids(&answer).len(), 1);
    }
    let refused = server.agent(&token, "/api/v1/history/search?q=sentinel").await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text
    );
    let audited = server.reads().await;
    assert!(
        audited.iter().filter(|r| r["decision"] == "deny").count() >= 3,
        "every refusal is audited"
    );
}

/// The live chat tools also search the history for a granted session, under
/// the same governance, and never serve a session token the live buffer;
/// a session token that grants no history source is refused as before
/// SDS8, and without a token they answer exactly as before.
#[tokio::test]
async fn chat_tools_search_history_when_the_session_holds_the_grant() {
    let server = start_server(granted()).await;
    server.seed_live_message().await;
    let session = server.session(None).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE]);
    let auth = Some(format!("AhSessionToken {token}"));

    let search = server
        .request(
            &server.session_base,
            "/api/v1/chat/tools/search-messages",
            auth.clone(),
            Some(json!({"query": "kestrel"})),
        )
        .await;
    assert_eq!(search.status, StatusCode::OK, "{}", search.text);
    // The live buffer holds a matching team-chat message, but a grant of
    // `llm-chat-history` is not a grant of the live channels: a session
    // token is served the history only.
    assert_eq!(search.body["messages"], json!([]), "{}", search.text);
    assert!(!search.text.contains(LIVE_MESSAGE), "{}", search.text);
    let history: Vec<&str> = search.body["history"]
        .as_array()
        .expect("history hits")
        .iter()
        .map(|hit| hit["conversation"]["id"].as_str().expect("id"))
        .collect();
    assert_eq!(history, [CHAT_ID], "only the granted source");
    assert!(!search.text.contains(SECRET));
    assert_eq!(
        server.governing_sources(&session).await,
        [LLM_CHAT_HISTORY_SOURCE]
    );

    let recent = server
        .request(
            &server.session_base,
            "/api/v1/chat/tools/recent-history",
            auth.clone(),
            Some(json!({"room_id": "c-sds8", "n": 2})),
        )
        .await;
    assert_eq!(recent.status, StatusCode::OK, "{}", recent.text);
    let messages = recent.body["history"]["messages"].as_array().expect("history messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["message"]["body"], "kestrel follow-up number 5");
    let live_room = server
        .request(
            &server.session_base,
            "/api/v1/chat/tools/recent-history",
            auth.clone(),
            Some(json!({"room_id": LIVE_ROOM})),
        )
        .await;
    assert_eq!(live_room.status, StatusCode::OK, "{}", live_room.text);
    assert_eq!(live_room.body["messages"], json!([]), "{}", live_room.text);
    assert!(!live_room.text.contains(LIVE_MESSAGE), "{}", live_room.text);
    let coding_room = server
        .request(
            &server.session_base,
            "/api/v1/chat/tools/recent-history",
            auth,
            Some(json!({"room_id": CODING_ID})),
        )
        .await;
    assert_eq!(coding_room.status, StatusCode::OK, "{}", coding_room.text);
    assert!(
        coding_room.body.get("history").is_none_or(Value::is_null),
        "{}",
        coding_room.text
    );

    // No history grant: a session token is refused on the chat tools, as it
    // was before SDS8 (the live buffer is not a source the token can name),
    // on the session listener and on the main port alike.
    let plain = server.session(None).await;
    let token = server.token(&plain, &[]);
    for base in [&server.session_base, &server.base] {
        for (path, body) in [
            (
                "/api/v1/chat/tools/search-messages",
                json!({"query": "kestrel"}),
            ),
            (
                "/api/v1/chat/tools/recent-history",
                json!({"room_id": LIVE_ROOM}),
            ),
        ] {
            let answer = server
                .request(
                    base,
                    path,
                    Some(format!("AhSessionToken {token}")),
                    Some(body),
                )
                .await;
            assert_eq!(
                answer.status,
                StatusCode::FORBIDDEN,
                "{base}{path}: {}",
                answer.text
            );
            assert_eq!(answer.problem(), Some("data-source-not-granted"), "{path}");
            assert!(
                !answer.text.contains(LIVE_MESSAGE),
                "{path}: {}",
                answer.text
            );
        }
    }
    // And without a token on the main port, as the manager agent calls it:
    // the live buffer, unchanged, and no history.
    let manager = server
        .request(
            &server.base,
            "/api/v1/chat/tools/search-messages",
            None,
            Some(json!({"query": "kestrel"})),
        )
        .await;
    assert_eq!(manager.status, StatusCode::OK, "{}", manager.text);
    assert_eq!(
        manager.body["messages"][0]["content"], LIVE_MESSAGE,
        "{}",
        manager.text
    );
    assert!(manager.body.get("history").is_none());
    let manager_recent = server
        .request(
            &server.base,
            "/api/v1/chat/tools/recent-history",
            None,
            Some(json!({"room_id": LIVE_ROOM})),
        )
        .await;
    assert_eq!(
        manager_recent.body["messages"][0]["content"], LIVE_MESSAGE,
        "{}",
        manager_recent.text
    );
    // A session token is still refused on every other non-data route.
    let other = server
        .request(
            &server.base,
            "/api/v1/chat/tools/get-user",
            Some(format!("AhSessionToken {token}")),
            Some(json!({"network": "telegram", "user_id": "1"})),
        )
        .await;
    assert_eq!(other.status, StatusCode::FORBIDDEN, "{}", other.text);
}

/// A refused history read in a chat tool serves no history and says why,
/// without failing the tool call.
#[tokio::test]
async fn a_refused_history_read_in_a_chat_tool_serves_no_history() {
    let restricted = DataAccessPolicy::default().with_agent_policy(
        LLM_CHAT_HISTORY_SOURCE,
        SourceAgentPolicy {
            agent_access: AgentAccess::Granted,
            allowed_providers: None,
            allowed_accounts: Some(vec![format!("claude:{ALLOWED_ACCOUNT}")]),
        },
    );
    let server = start_server(restricted).await;
    let session = server.session(Some(OTHER_ACCOUNT)).await;
    let token = server.token(&session, &[LLM_CHAT_HISTORY_SOURCE]);
    let answer = server
        .request(
            &server.session_base,
            "/api/v1/chat/tools/search-messages",
            Some(format!("AhSessionToken {token}")),
            Some(json!({"query": "kestrel"})),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    assert_eq!(answer.body["history"], json!([]));
    assert!(
        answer.body["historyError"].as_str().is_some_and(|e| e.starts_with("403")),
        "{}",
        answer.text
    );
    assert!(!answer.text.contains(SENTINEL));
}

/// A human reads through a GUI token: every source, listed and searched.
#[tokio::test]
async fn a_human_ui_reads_every_source() {
    let server = start_server(DataAccessPolicy::default()).await;
    let answer = server.ui("/api/v1/history/search?q=kestrel").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text);
    assert_eq!(hit_ids(&answer).len(), 2);
    assert!(
        !answer.text.contains(SECRET),
        "a human's content is masked by default"
    );
    let list = server.ui("/api/v1/history/conversations?source=session-history").await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert_eq!(list.body["conversations"][0]["id"], CODING_ID);
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS8 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds8-fixture-branch".to_string()),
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
