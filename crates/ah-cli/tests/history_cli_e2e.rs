// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS8: `ah history`, `ah mcp history` and the `ah chat-history` view,
//! driven end to end: the real `ah` binary, as a session runs it (with
//! `AH_SESSION_TOKEN` and `AH_DAEMON_SESSION_URL`), against a real daemon
//! (`Server::with_state` over `DefaultServerDependencies` and a real SQLite
//! file) on loopback with its token-only session listener
//! (`specs/Sensitive-Data-Sources.md` § "History conversation model and
//! delivery as implemented (SDS8)"). The sandboxed run of the same commands
//! is `e2e_sandboxed_agent_reaches_granted_source_only_through_daemon` in
//! `tests/sandbox_repository_boundary.rs`.
//!
//! Every `ah` run gets its own home, configuration, data and `AH_HOME`
//! directories, so nothing reaches the real home.
//!
//! Mock justification: the history master key comes from `FixedKeys`, a
//! constant key source, because the production loader would read or create
//! a key in this host's real OS credential store (it is tested on its own in
//! `ah_local_db::chat_history_keys`). Every account, token and transcript is
//! an invented fixture.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::data_sources::{
    DataAccessPolicy, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE, SourceAgentPolicy,
};
use ah_domain_types::conversation::{
    ConversationTranscript, HistoryConversations, HistorySearchResults, HistorySources,
    HistoryThread,
};
use ah_local_db::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryKeySource, ChatHistoryResult, ChatOrigin,
    ChatRole, ChatSurface, ChatTurn, CodingSessionIndexInput, EncryptedChatHistoryStore,
    SymmetricKey, TenantContext, UpsertChatSessionRequest,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::{Value, json};

const SENTINEL: &str = "SDS8 cli sentinel the copper heron wades at noon";
const CHAT_ID: &str = "chatgpt:fixture.user@example.invalid:c-cli";
const CODING_ID: &str = "coding-sds8-cli";
const ACCOUNT: &str = "fixture.user@example.invalid";
const SECRET: &str = "ghp_Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x4B; 32]))
    }
}

struct Daemon {
    session_url: String,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    db: Arc<ah_local_db::Database>,
    runtime: tokio::runtime::Runtime,
    _temp: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let temp = tempfile::tempdir().expect("tempdir");
        let policy = DataAccessPolicy::default()
            .with_agent_policy(LLM_CHAT_HISTORY_SOURCE, SourceAgentPolicy::granted())
            .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            data_access_policy: policy,
            ..ServerConfig::default()
        };
        let (session_url, sdk_tokens, session_store, db) = runtime.block_on(async {
            let deps =
                DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
            let (mut state, _aborts) = deps.into_state_with_abort_handles();
            state.chat_history_keys = Arc::new(FixedKeys);
            seed(&state).await;
            let sdk_tokens = Arc::clone(&state.sdk_tokens);
            let session_store = Arc::clone(&state.session_store);
            let db = Arc::clone(&state.db);
            let index_state = state.clone();
            let server = Server::with_state(config, state).await.expect("server");
            let bound = server.bind().await.expect("bind");
            let base = format!("http://{}", bound.local_addr());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
            // The value a launched session really gets (`SessionCapabilities`):
            // `http://<addr>/api/v1`.
            let session_url = ah_rest_server::data_auth::session_listener_url(
                listener.local_addr().expect("addr"),
            );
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
            // The server opens the session index in the background, and a
            // history read while it opens is answered 503 ("the session index
            // is still opening") by design (specs/Encrypted-Chat-History-Database.md,
            // "The migration never blocks the server", step 1). These tests are
            // about the reads, so they start once the store is ready.
            ah_rest_server::session_index::index_store_when_ready(
                &index_state,
                Duration::from_secs(60),
            )
            .await
            .expect("the session index opens");
            (session_url, sdk_tokens, session_store, db)
        });
        Self {
            session_url,
            sdk_tokens,
            session_store,
            db,
            runtime,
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
}

async fn seed(state: &ah_rest_server::state::AppState) {
    let store = EncryptedChatHistoryStore::open_with_key_source(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await
    .expect("store");
    let mut extra_metadata = std::collections::BTreeMap::new();
    extra_metadata.insert("account_email".to_string(), ACCOUNT.to_string());
    store
        .upsert_session(&UpsertChatSessionRequest {
            session_id: CHAT_ID.to_string(),
            provider: "chatgpt".to_string(),
            profile_name: "fixture-profile".to_string(),
            provider_conversation_id: Some("c-cli".to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            created_at: "2026-10-24T08:00:00Z".to_string(),
            updated_at: "2026-10-24T08:05:00Z".to_string(),
            payload: ChatConversationPayload {
                title: "Copper heron notes".to_string(),
                provider_url: None,
                model: None,
                turns: (0..5)
                    .map(|i| ChatTurn {
                        turn_index: i,
                        role: if i % 2 == 0 {
                            ChatRole::User
                        } else {
                            ChatRole::Assistant
                        },
                        content: match i {
                            0 => SENTINEL.to_string(),
                            1 => format!("the heron log token is {SECRET}"),
                            n => format!("heron follow-up {n}"),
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
        .expect("chat");
    store
        .index_coding_session(&CodingSessionIndexInput {
            session_id: CODING_ID.to_string(),
            task_id: Some("task-sds8-cli".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "Heron renderer".to_string(),
            working_dir: None,
            ahr_path: None,
            created_at: "2026-10-23T08:00:00Z".to_string(),
            updated_at: "2026-10-23T09:00:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: "the heron renderer flickers".to_string(),
                created_at: None,
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("coding");
}

/// An `ah` command as a session runs it, in its own fixture home.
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

fn json_of<T: serde::de::DeserializeOwned>(output: &Output, what: &str) -> T {
    serde_json::from_str(&ok_stdout(output, what)).unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// `ah history sources|list|search|show|thread` in a session, Markdown and
/// JSON; a session token never leaks into the output.
#[test]
fn ah_history_reads_through_the_daemon_with_the_session_token() {
    let daemon = Daemon::start();
    let home = tempfile::tempdir().expect("home");
    let token = daemon.token(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);
    let url = Some(daemon.session_url.as_str());
    let session = |args: &[&str]| run(&mut ah(home.path(), Some(&token), url, args));

    let sources: HistorySources = json_of(&session(&["history", "sources", "--json"]), "sources");
    assert_eq!(sources.sources.len(), 2);
    let markdown = ok_stdout(&session(&["history", "sources"]), "sources markdown");
    assert!(markdown.starts_with("# History sources"), "{markdown}");

    let results: HistorySearchResults = json_of(
        &session(&["history", "search", "copper heron", "--format", "json"]),
        "search",
    );
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].conversation.id, CHAT_ID);
    let markdown = ok_stdout(&session(&["history", "search", "heron"]), "search markdown");
    assert!(
        markdown.contains(CHAT_ID) && markdown.contains(CODING_ID),
        "{markdown}"
    );
    assert!(!markdown.contains(SECRET), "{markdown}");

    let transcript: ConversationTranscript =
        json_of(&session(&["history", "show", CHAT_ID, "--json"]), "show");
    assert_eq!(transcript.messages[0].message.body, SENTINEL);
    assert!(!serde_json::to_string(&transcript).expect("json").contains(SECRET));
    let markdown = ok_stdout(&session(&["history", "show", CHAT_ID]), "show markdown");
    assert!(markdown.starts_with("# Copper heron notes\n"), "{markdown}");
    assert!(markdown.contains(SENTINEL));
    assert!(markdown.contains("[masked: github-token"), "{markdown}");

    let thread: HistoryThread = json_of(
        &session(&[
            "history",
            "thread",
            CHAT_ID,
            "--message",
            "2",
            "--before",
            "1",
            "--after",
            "1",
            "--json",
        ]),
        "thread",
    );
    assert_eq!(
        thread.messages.iter().map(|m| m.id().to_string()).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );
    let list: HistoryConversations = json_of(
        &session(&["history", "list", "--source", "session-history", "--json"]),
        "list",
    );
    assert!(list.conversations.iter().all(|c| c.source == SESSION_HISTORY_SOURCE));
    assert!(list.conversations.iter().any(|c| c.id == CODING_ID));

    for output in [
        session(&["history", "search", "heron", "--json"]),
        session(&["history", "show", CHAT_ID]),
    ] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(&token));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
    }
}

/// The chat-history view matches `ah history`: inside a session `ah
/// chat-history list|search|show` are the `llm-chat-history` view of `ah
/// history`, through the daemon.
#[test]
fn the_chat_history_view_matches_ah_history() {
    let daemon = Daemon::start();
    let home = tempfile::tempdir().expect("home");
    let token = daemon.token(&[LLM_CHAT_HISTORY_SOURCE]);
    let url = Some(daemon.session_url.as_str());
    let session = |args: &[&str]| run(&mut ah(home.path(), Some(&token), url, args));

    let viewed: ConversationTranscript = json_of(
        &session(&["chat-history", "show", CHAT_ID, "--json"]),
        "chat-history show",
    );
    let direct: ConversationTranscript = json_of(
        &session(&["history", "show", CHAT_ID, "--json"]),
        "history show",
    );
    assert_eq!(viewed, direct);

    let viewed: HistoryConversations = json_of(
        &session(&["chat-history", "list", "--json"]),
        "chat-history list",
    );
    let direct: HistoryConversations = json_of(
        &session(&["history", "list", "--source", "llm-chat-history", "--json"]),
        "history list",
    );
    assert_eq!(viewed, direct);
    assert_eq!(viewed.conversations.len(), 1);

    let viewed: HistorySearchResults = json_of(
        &session(&[
            "chat-history",
            "search",
            "heron",
            "--kind",
            "chat",
            "--json",
        ]),
        "chat-history search",
    );
    let direct: HistorySearchResults = json_of(
        &session(&[
            "history",
            "search",
            "heron",
            "--source",
            "llm-chat-history",
            "--json",
        ]),
        "history search",
    );
    let shape = |results: &HistorySearchResults| {
        results
            .hits
            .iter()
            .map(|hit| {
                (
                    hit.conversation.clone(),
                    hit.snippet.clone(),
                    hit.matched_message.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&viewed), shape(&direct));
    assert_eq!(viewed.sources, direct.sources);

    // The narrowed grant holds through the view: coding sessions are not
    // granted, so asking for them is refused rather than read directly.
    let refused = session(&["chat-history", "list", "--kind", "coding", "--json"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("403 data-source-not-granted"), "{stderr}");
    // A bulk export is not a session read.
    let export = session(&[
        "chat-history",
        "export",
        "--to-device",
        "x",
        "--output",
        "x.ahh",
    ]);
    assert!(!export.status.success());
    assert!(
        String::from_utf8_lossy(&export.stderr).contains("not available inside an agent session")
    );
}

/// Failing closed: a session without a grant gets `403` from the daemon; a
/// token without the listener never falls back to another way in; `ah mcp
/// history` does not run outside a session.
#[test]
fn ungranted_and_unreachable_sessions_fail_closed() {
    let daemon = Daemon::start();
    let home = tempfile::tempdir().expect("home");
    let token = daemon.token(&[]);
    let output = run(&mut ah(
        home.path(),
        Some(&token),
        Some(&daemon.session_url),
        &["history", "search", "heron"],
    ));
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("403 data-source-not-granted"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("heron"));

    let output = run(&mut ah(
        home.path(),
        Some(&token),
        None,
        &["history", "sources"],
    ));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("AH_DAEMON_SESSION_URL"));

    let output = run(ah(home.path(), None, None, &["mcp", "history"]).stdin(Stdio::null()));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("runs only inside"));
}

/// Speak MCP to `ah mcp history`: send `requests`, one per line, and read one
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

fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
}

/// The four MCP tools under the session's token: the same view as the CLI;
/// a session without the grant gets a `403` tool error.
#[test]
fn ah_mcp_history_serves_the_four_tools_under_the_session_token() {
    let daemon = Daemon::start();
    let home = tempfile::tempdir().expect("home");
    let token = daemon.token(&[LLM_CHAT_HISTORY_SOURCE]);
    let responses = mcp_session(
        home.path(),
        &token,
        &daemon.session_url,
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            call(3, "history_list_sources", json!({})),
            call(4, "history_search", json!({"query": "\"copper heron\""})),
            call(
                5,
                "history_get_conversation",
                json!({"conversation_id": CHAT_ID}),
            ),
            call(
                6,
                "history_get_thread",
                json!({"conversation_id": CHAT_ID, "message_id": "0", "after": 1}),
            ),
            call(
                7,
                "history_search",
                json!({"query": "heron", "sources": ["session-history"]}),
            ),
            call(8, "history_search", json!({})),
            json!({"jsonrpc": "2.0", "id": 9, "method": "no/such"}),
        ],
    );
    assert_eq!(responses.len(), 9, "{responses:?}");
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "ah-history");
    assert_eq!(
        responses[1]["result"]["tools"].as_array().map(Vec::len),
        Some(5)
    );
    let sources = &responses[2]["result"];
    assert_eq!(sources["isError"], false, "{sources}");
    assert_eq!(
        sources["structuredContent"]["sources"][0]["source"],
        LLM_CHAT_HISTORY_SOURCE
    );
    assert_eq!(
        sources["structuredContent"]["sources"].as_array().map(Vec::len),
        Some(1)
    );
    let search = &responses[3]["result"];
    assert_eq!(search["isError"], false, "{search}");
    assert_eq!(
        search["structuredContent"]["hits"][0]["conversation"]["id"],
        CHAT_ID
    );
    assert!(
        search["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("# History search"))
    );
    let conversation = &responses[4]["result"];
    assert_eq!(
        conversation["structuredContent"]["messages"][0]["message"]["body"],
        SENTINEL
    );
    assert!(!conversation.to_string().contains(SECRET));
    let thread = &responses[5]["result"];
    assert_eq!(
        thread["structuredContent"]["messages"].as_array().map(Vec::len),
        Some(2)
    );
    let refused = &responses[6]["result"];
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(refused["structuredContent"]["status"], 403);
    assert_eq!(
        refused["structuredContent"]["problem"],
        "data-source-not-granted"
    );
    assert_eq!(responses[7]["result"]["isError"], true, "a missing query");
    assert_eq!(responses[8]["error"]["code"], -32601);

    // A session without any history grant: 403 on the MCP surface too.
    let ungranted = daemon.token(&[]);
    let responses = mcp_session(
        home.path(),
        &ungranted,
        &daemon.session_url,
        &[call(1, "history_search", json!({"query": "heron"}))],
    );
    assert_eq!(responses[0]["result"]["isError"], true);
    assert_eq!(responses[0]["result"]["structuredContent"]["status"], 403);
    assert!(!responses[0].to_string().contains(SENTINEL));
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS8 cli fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds8-cli-fixture".to_string()),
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
