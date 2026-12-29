// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the history adapters end to end, as a user and an agent meet them
//! (`specs/Sensitive-Data-Sources.md` § "History adapters as implemented
//! (SDS9)", SDS-AREQ9: "an agent finds and reads a Slack thread, an e-mail
//! thread and a web LLM conversation with one search command and gets
//! normalized transcripts").
//!
//! A real daemon (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite file) is configured with two history accounts, a Slack
//! workspace and a Gmail mailbox, whose credentials are sealed in a real
//! vault in a temporary directory (opened with its passphrase, as
//! `AH_VAULT_PASSPHRASE` opens it). A human's UI token starts the sync
//! (`POST /api/v1/history/sync`); the daemon runs the real Slack and Gmail
//! adapters, with their real HTTP clients, against loopback servers. The
//! agent then runs the real `ah` binary with a session's token: one `ah
//! history search` spans the Slack, e-mail and LLM-chat sources, `ah history
//! show` prints each hit as a normalized transcript, and a narrowed grant
//! loses the excluded source.
//!
//! Mock justification: the platforms are the only doubles. Slack's Web API
//! and Gmail's REST API are `wiremock` servers answering in the shapes the
//! platforms document (no live account may be used, and no test may reach
//! the network); the web LLM conversation is ingested by a deterministic
//! adapter double through the same sync driver the daemon's adapters use,
//! because the web LLM backfill drives a browser and has its own suites. The
//! history master key comes from `FixedKeys`, a constant key source, because
//! the production loader would use this host's OS credential store. Every
//! `ah` run gets its own fixture home. Every workspace, address, message and
//! token is invented.

use ah_process_output::ReliableOutput;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::data_sources::history_accounts::HistoryAccounts;
use ah_config_types::data_sources::{
    DataAccessPolicy, EMAIL_SOURCE, LLM_CHAT_HISTORY_SOURCE, MESSAGES_SOURCE, SourceAgentPolicy,
};
use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    HistorySearchResults, InboundMessage,
};
use ah_local_db::history::{
    AdapterPage, EncryptedHistoryStore, HistoryAdapter, SyncAccount, sync_adapter,
};
use ah_local_db::{
    ChatHistoryKeySource, ChatHistoryResult, EncryptedChatHistoryStore, SymmetricKey, TenantContext,
};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::endpoint_brokers::{SharedEndpointCredentials, VaultEndpointCredentials};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use base64::Engine as _;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The words every source's fixture shares.
const SHARED: &str = "vermilion kestrel";
const SLACK_TOKEN: &str = "xoxp-0000-fixture-sds9-e2e";
const GMAIL_TOKEN: &str = "ya29.fixture-sds9-e2e";
const VAULT_PASSPHRASE: &str = "fixture vault passphrase for sds9";
const SELF_ADDRESS: &str = "fixture.self@mail.example";

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5E; 32]))
    }
}

/// The deterministic web LLM chat adapter double: one page, one account.
struct LlmChatDouble;

#[async_trait::async_trait]
impl HistoryAdapter for LlmChatDouble {
    fn source(&self) -> &str {
        LLM_CHAT_HISTORY_SOURCE
    }
    fn partition(&self) -> Option<&str> {
        Some("chatgpt:fixture.self@mail.example")
    }
    fn account(&self) -> Option<SyncAccount> {
        Some(SyncAccount {
            platform: "chatgpt".to_string(),
            account_id: "user-SDS9fixtureAccount000001".to_string(),
            label: Some(SELF_ADDRESS.to_string()),
        })
    }
    async fn fetch_page(&self, _position: Option<&str>) -> Result<AdapterPage, String> {
        let message = |id: &str, role: HistoryAuthorRole, body: &str, at: &str| HistoryMessage {
            message: InboundMessage {
                channel_type: "chatgpt".to_string(),
                platform_message_id: id.to_string(),
                platform_chat_id: "c-sds9".to_string(),
                platform_user_id: if role == HistoryAuthorRole::SelfUser {
                    SELF_ADDRESS.to_string()
                } else {
                    "chatgpt".to_string()
                },
                author_display: None,
                body: body.to_string(),
                timestamp: 0,
                thread_ref: None,
            },
            role,
            platform_time: Some(at.to_string()),
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        };
        Ok(AdapterPage {
            conversations: vec![ConversationTranscript {
                conversation: Conversation {
                    id: format!("chatgpt:{SELF_ADDRESS}:c-sds9"),
                    source: LLM_CHAT_HISTORY_SOURCE.to_string(),
                    partition: Some(format!("chatgpt:{SELF_ADDRESS}")),
                    platform: "chatgpt".to_string(),
                    platform_conversation_id: Some("c-sds9".to_string()),
                    unit: ConversationUnit::BoundedThread,
                    title: "Tracking prompt".to_string(),
                    participants: vec![SELF_ADDRESS.to_string(), "chatgpt".to_string()],
                    first_activity: Some("2026-10-21T08:00:00.000Z".to_string()),
                    last_activity: Some("2026-10-21T08:01:00.000Z".to_string()),
                    message_count: 2,
                    url: None,
                },
                messages: vec![
                    message(
                        "0",
                        HistoryAuthorRole::SelfUser,
                        &format!("Draft a {SHARED} tracking prompt"),
                        "2026-10-21T08:00:00.000Z",
                    ),
                    message(
                        "1",
                        HistoryAuthorRole::Llm,
                        "Here is a prompt.",
                        "2026-10-21T08:01:00.000Z",
                    ),
                ],
            }],
            next_position: Some("done".to_string()),
            complete: true,
        })
    }
}

/// Slack's Web API for one workspace with one threaded channel.
async fn slack_double() -> MockServer {
    let server = MockServer::start().await;
    let bearer = format!("Bearer {SLACK_TOKEN}");
    let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
    Mock::given(method("GET"))
        .and(path("/api/auth.test"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(ok(
            json!({"ok": true, "team_id": "T0SDS9", "user_id": "U0SELF",
            "team": "Fixture Lab", "url": "https://fixture-lab.slack.invalid/"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users.conversations"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(ok(
            json!({"ok": true, "channels": [{"id": "C0LAB", "name": "field-notes"}],
            "response_metadata": {"next_cursor": ""}}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/conversations.history"))
        .and(query_param("channel", "C0LAB"))
        .respond_with(ok(json!({"ok": true, "messages": [
            {"ts": "1792483200.000100", "user": "U0ADA",
             "text": format!("*Plan*: the {SHARED} migration starts monday, <@U0SELF>"),
             "thread_ts": "1792483200.000100", "reply_count": 1}
        ]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/conversations.replies"))
        .respond_with(ok(json!({"ok": true, "messages": [
            {"ts": "1792483200.000100", "user": "U0ADA", "text": "root",
             "thread_ts": "1792483200.000100"},
            {"ts": "1792483260.000100", "user": "U0SELF", "text": "_counting_ them",
             "thread_ts": "1792483200.000100"}
        ]})))
        .mount(&server)
        .await;
    for (id, name) in [("U0ADA", "Fixture Ada"), ("U0SELF", "Fixture Self")] {
        Mock::given(method("GET"))
            .and(path("/api/users.info"))
            .and(query_param("user", id))
            .respond_with(ok(json!({"ok": true, "user": {"id": id,
                "profile": {"display_name": name}}})))
            .mount(&server)
            .await;
    }
    server
}

/// Gmail's REST API for one mailbox with one thread.
async fn gmail_double() -> MockServer {
    let server = MockServer::start().await;
    let bearer = format!("Bearer {GMAIL_TOKEN}");
    let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
    let raw = format!(
        "Message-ID: <budget@mail.example>\r\nFrom: Fixture Bea <bea@mail.example>\r\n\
         To: {SELF_ADDRESS}\r\nSubject: Field budget\r\nDate: Tue, 20 Oct 2026 10:00:00 +0000\r\n\
         Content-Type: text/html; charset=utf-8\r\n\r\n\
         <p>The <b>{SHARED}</b> budget is approved.</p>\r\n"
    );
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/profile"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(ok(json!({"emailAddress": SELF_ADDRESS})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/threads"))
        .respond_with(ok(json!({"threads": [{"id": "t-budget"}]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/threads/t-budget"))
        .respond_with(ok(json!({"id": "t-budget", "messages": [
            {"id": "m-budget", "internalDate": "1792490400000"}]})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/messages/m-budget"))
        .respond_with(ok(json!({"id": "m-budget",
            "raw": base64::engine::general_purpose::URL_SAFE.encode(raw)})))
        .mount(&server)
        .await;
    server
}

/// A real vault in `dir` holding both accounts' credentials.
fn seal_vault(dir: &std::path::Path) {
    let mut vault = ah_vault::Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the fixture vault");
    for (name, service, secret) in [
        ("fixture-slack", "slack", SLACK_TOKEN),
        ("fixture-gmail", "gmail", GMAIL_TOKEN),
    ] {
        let payload =
            json!({"name": name, "service": service, "kind": "api_key", "secret": secret});
        vault
            .seal_service_credential(name, service, &serde_json::to_vec(&payload).expect("json"))
            .expect("seal");
    }
    vault.lock();
}

struct Daemon {
    base: String,
    session_url: String,
    ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    db: Arc<ah_local_db::Database>,
    runtime: tokio::runtime::Runtime,
    _slack: MockServer,
    _gmail: MockServer,
    _temp: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let temp = tempfile::tempdir().expect("tempdir");
        let (slack, gmail) =
            runtime.block_on(async { (slack_double().await, gmail_double().await) });
        let vault_dir = temp.path().join("credentials");
        std::fs::create_dir_all(&vault_dir).expect("vault dir");
        seal_vault(&vault_dir);
        let credentials: SharedEndpointCredentials = Arc::new(VaultEndpointCredentials::new(
            vault_dir,
            Some(VAULT_PASSPHRASE.to_string()),
        ));
        let user_layer = json!({"history-accounts": {
            "lab-slack": {"platform": "slack", "credential": "vault:fixture-slack",
                          "api-base": format!("{}/api", slack.uri()), "account": "T0SDS9.U0SELF"},
            "self-mail": {"platform": "gmail", "credential": "vault:fixture-gmail",
                          "api-base": gmail.uri()},
            // A credential the vault does not hold.
            "broken-mail": {"platform": "gmail", "credential": "vault:fixture-missing",
                            "api-base": gmail.uri()}
        }});
        let accounts = HistoryAccounts::from_layers([(
            "user",
            ah_config_types::policy_floor::ConfigScopeTier::Configured,
            &user_layer,
        )])
        .expect("accounts");
        let policy = DataAccessPolicy::default()
            .with_agent_policy(LLM_CHAT_HISTORY_SOURCE, SourceAgentPolicy::granted())
            .with_agent_policy(MESSAGES_SOURCE, SourceAgentPolicy::granted())
            .with_agent_policy(EMAIL_SOURCE, SourceAgentPolicy::granted())
            .with_history_accounts(accounts);
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            data_access_policy: policy,
            endpoint_credentials: Some(credentials),
            ..ServerConfig::default()
        };
        let (base, session_url, ui_auth, sdk_tokens, session_store, db) = runtime.block_on(async {
            let deps =
                DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
            let (mut state, _aborts) = deps.into_state_with_abort_handles();
            state.chat_history_keys = Arc::new(FixedKeys);
            // The web LLM chat, ingested through the sync driver.
            let store = EncryptedHistoryStore::new(
                EncryptedChatHistoryStore::open_with_key_source(
                    state.db.pool().clone(),
                    state.chat_history_keys.clone(),
                )
                .await
                .expect("store"),
            );
            let cursor = sync_adapter(&store, &LlmChatDouble, 5).await.expect("llm chat");
            assert!(cursor.complete);
            let ui_auth = Arc::clone(&state.ui_auth);
            let sdk_tokens = Arc::clone(&state.sdk_tokens);
            let session_store = Arc::clone(&state.session_store);
            let db = Arc::clone(&state.db);
            let index_state = state.clone();
            let server = Server::with_state(config, state).await.expect("server");
            let bound = server.bind().await.expect("bind");
            let base = format!("http://{}", bound.local_addr());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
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
                    "the daemon did not start"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // The server opens the session index in the background, and until
            // it is open a history request is answered 503 by design
            // (specs/Encrypted-Chat-History-Database.md, "The migration never
            // blocks the server", step 1). This test is about the sync and the
            // search, so it starts once the store is ready.
            ah_rest_server::session_index::index_store_when_ready(
                &index_state,
                Duration::from_secs(60),
            )
            .await
            .expect("the session index opens");
            (base, session_url, ui_auth, sdk_tokens, session_store, db)
        });
        Self {
            base,
            session_url,
            ui_auth,
            sdk_tokens,
            session_store,
            db,
            runtime,
            _slack: slack,
            _gmail: gmail,
            _temp: temp,
        }
    }

    /// A live session's capability token listing `sources`.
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

    /// `POST /api/v1/history/sync` of `accounts` with `authorization`.
    fn sync(&self, base: &str, authorization: &str, accounts: &[&str]) -> (u16, Value) {
        self.runtime.block_on(async {
            let response = reqwest::Client::new()
                .post(format!("{base}/api/v1/history/sync"))
                .header("authorization", authorization)
                .json(&json!({"accounts": accounts}))
                .send()
                .await
                .expect("sync request");
            let status = response.status().as_u16();
            (status, response.json().await.unwrap_or(Value::Null))
        })
    }
}

fn ah(home: &std::path::Path, token: &str, url: &str, args: &[&str]) -> Command {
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
        .env_remove("AH_DATA_SOURCE_GRANT")
        .env("AH_SESSION_TOKEN", token)
        .env("AH_DAEMON_SESSION_URL", url);
    command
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

fn json_of<T: serde::de::DeserializeOwned>(output: &Output, what: &str) -> T {
    serde_json::from_str(&ok_stdout(output, what)).unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// The plan's SDS9 test: with Slack, e-mail and LLM-chat sources ingested
/// from test doubles, one `ah history search` returns hits from all three
/// with normalized transcripts, and narrowing the session's grant removes
/// the excluded source from the results.
#[test]
fn e2e_one_search_spans_slack_email_and_llm_chat_sources() {
    let daemon = Daemon::start();

    // The human starts the sync; the daemon runs the real adapters.
    let ui = format!(
        "AhUiToken {}",
        daemon.ui_auth.mint(UiCredentialKind::GuiToken).expect("UI token")
    );
    let (status, reports) = daemon.sync(&daemon.base, &ui, &["lab-slack", "self-mail"]);
    assert_eq!(status, 200, "{reports}");
    let reports = reports["accounts"].as_array().cloned().unwrap_or_default();
    assert_eq!(reports.len(), 2, "{reports:?}");
    for report in &reports {
        assert_eq!(report["status"], "synced", "{report}");
        assert_eq!(report["written"], 1, "{report}");
    }
    let partitions: Vec<&str> = reports.iter().filter_map(|r| r["partition"].as_str()).collect();
    assert_eq!(
        partitions,
        ["slack:T0SDS9.U0SELF", "gmail:fixture.self@mail.example"]
    );
    let text = serde_json::to_string(&reports).expect("json");
    assert!(
        !text.contains(SLACK_TOKEN) && !text.contains(GMAIL_TOKEN),
        "{text}"
    );

    // A credential the vault does not hold fails that account, saying why
    // and nothing secret; an account that is not configured is 404.
    let (status, broken) = daemon.sync(&daemon.base, &ui, &["broken-mail"]);
    assert_eq!(status, 200, "{broken}");
    assert_eq!(broken["accounts"][0]["status"], "failed", "{broken}");
    assert_eq!(broken["accounts"][0]["errorKind"], "credential", "{broken}");
    let (status, _) = daemon.sync(&daemon.base, &ui, &["not-configured"]);
    assert_eq!(status, 404);

    // An agent session cannot start a sync, on either listener.
    let agent = format!("AhSessionToken {}", daemon.token(&[MESSAGES_SOURCE]));
    for base in [&daemon.base, &daemon.session_url] {
        let (status, body) = daemon.sync(base, &agent, &[]);
        assert_eq!(status, 403, "{base}: {body}");
    }

    // Every sync is audited, by the account's configured name: never the
    // provider account id its partition holds, nor a credential.
    let audit = daemon.runtime.block_on(async {
        reqwest::Client::new()
            .get(format!(
                "{}/api/v1/audit/data-sources?verify=true&limit=1000",
                daemon.base
            ))
            .header("authorization", &ui)
            .send()
            .await
            .expect("audit")
            .text()
            .await
            .expect("audit body")
    });
    let audit: Value = serde_json::from_str(&audit).expect("audit json");
    let syncs: Vec<&Value> = audit["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["verb"] == "data-source.sync")
        .collect();
    let mut accounts: Vec<&str> =
        syncs.iter().filter_map(|r| r["detail"]["account"].as_str()).collect();
    accounts.sort_unstable();
    assert_eq!(
        accounts,
        ["broken-mail", "lab-slack", "self-mail"],
        "{audit}"
    );
    let text = serde_json::to_string(&syncs).expect("json");
    for secret in [SLACK_TOKEN, GMAIL_TOKEN, "T0SDS9", SELF_ADDRESS] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    assert_eq!(audit["chain"]["verified"], true, "{audit}");

    // One search across the three sources, by the real `ah` in a session.
    let home = tempfile::tempdir().expect("home");
    let token = daemon.token(&[LLM_CHAT_HISTORY_SOURCE, MESSAGES_SOURCE, EMAIL_SOURCE]);
    let session = |token: &str, args: &[&str]| {
        ah(home.path(), token, &daemon.session_url, args)
            .reliable_output()
            .expect("run ah")
    };
    let results: HistorySearchResults = json_of(
        &session(&token, &["history", "search", SHARED, "--json"]),
        "search",
    );
    let mut sources: Vec<&str> =
        results.hits.iter().map(|h| h.conversation.source.as_str()).collect();
    sources.sort_unstable();
    assert_eq!(
        sources,
        [EMAIL_SOURCE, LLM_CHAT_HISTORY_SOURCE, MESSAGES_SOURCE],
        "{results:?}"
    );
    let markdown = ok_stdout(
        &session(&token, &["history", "search", SHARED]),
        "search markdown",
    );
    assert!(
        markdown.contains("field-notes") && markdown.contains("Field budget"),
        "{markdown}"
    );

    // Each hit is a normalized transcript.
    for hit in &results.hits {
        let transcript: ConversationTranscript = json_of(
            &session(&token, &["history", "show", &hit.conversation.id, "--json"]),
            "show",
        );
        assert_eq!(
            transcript.conversation, hit.conversation,
            "the hit names the transcript"
        );
        match transcript.conversation.source.as_str() {
            MESSAGES_SOURCE => {
                assert_eq!(
                    transcript.conversation.partition.as_deref(),
                    Some("slack:T0SDS9.U0SELF")
                );
                assert_eq!(
                    transcript.conversation.unit,
                    ConversationUnit::SlidingWindow
                );
                assert_eq!(
                    transcript.messages[0].message.body,
                    format!("**Plan**: the {SHARED} migration starts monday, @Fixture Self")
                );
                assert_eq!(
                    transcript.messages[0].message.author_display.as_deref(),
                    Some("Fixture Ada")
                );
                let reply = &transcript.messages[1];
                assert_eq!(reply.role, HistoryAuthorRole::SelfUser);
                assert_eq!(reply.message.body, "*counting* them");
                assert_eq!(reply.reply_to.as_deref(), Some("1792483200.000100"));
            }
            EMAIL_SOURCE => {
                assert_eq!(
                    transcript.conversation.unit,
                    ConversationUnit::BoundedThread
                );
                assert_eq!(transcript.conversation.title, "Field budget");
                assert_eq!(
                    transcript.messages[0].message.body,
                    format!("**Field budget**\n\nThe **{SHARED}** budget is approved.")
                );
                assert_eq!(
                    transcript.messages[0].message.author_display.as_deref(),
                    Some("Fixture Bea")
                );
            }
            LLM_CHAT_HISTORY_SOURCE => {
                assert_eq!(transcript.messages[1].role, HistoryAuthorRole::Llm);
            }
            other => panic!("unexpected source {other}"),
        }
        let markdown = ok_stdout(
            &session(&token, &["history", "show", &hit.conversation.id]),
            "show markdown",
        );
        assert!(
            markdown.starts_with(&format!("# {}\n", hit.conversation.title)),
            "{markdown}"
        );
    }

    // A narrowed grant: the excluded source disappears from the results and
    // asking for it is refused.
    let narrowed = daemon.token(&[LLM_CHAT_HISTORY_SOURCE, EMAIL_SOURCE]);
    let results: HistorySearchResults = json_of(
        &session(&narrowed, &["history", "search", SHARED, "--json"]),
        "narrowed search",
    );
    let mut sources: Vec<&str> =
        results.hits.iter().map(|h| h.conversation.source.as_str()).collect();
    sources.sort_unstable();
    assert_eq!(sources, [EMAIL_SOURCE, LLM_CHAT_HISTORY_SOURCE]);
    let refused = session(
        &narrowed,
        &["history", "search", SHARED, "--source", MESSAGES_SOURCE],
    );
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("403 data-source-not-granted"), "{stderr}");

    // `ah history sync` is the user's: inside a session it is refused
    // before the daemon is asked.
    let refused = session(&token, &["history", "sync"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("outside a session"));
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS9 adapters fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds9-adapters-fixture".to_string()),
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
