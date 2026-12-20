// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real single-user server for the `ah manager ask` tests (FM28,
//! `specs/Manager-Agent.md` § Questions from the command line): the
//! production dependencies over a temporary SQLite database and recordings
//! directory, bound on a loopback port **and** on its token-only session
//! listener (`specs/Sensitive-Data-Sources.md` § "Session listener"), the
//! port an asking session reaches it on.
//!
//! Included with `#[path = "common/manager_ask_server.rs"] mod
//! manager_ask_server;` by `manager_ask_conversations.rs` and
//! `manager_turn_router.rs`.
//!
//! What stands in, and why: the Manager's model is a
//! [`ScriptedManagerLlm`], installed in the server's Manager slot after it
//! started (so no evaluation scheduler runs over it): it answers each
//! question's kick-off with a fixed text and records the prompts it was
//! given. That is the only mock. The sessions are real rows of the server's
//! session store with real capability tokens minted by the server's issuer,
//! as the executor mints them; no agent process runs, so a session's events
//! (a Manager session's ended turn) are appended to the store as a recorder
//! appends them.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use ah_config_types::manager::ManagerContextConfig;
use ah_manager_agent::decision::{ManagerSituation, ScriptedManagerLlm};
use ah_manager_agent::seed::JournalWindow;
use ah_manager_agent::spawn::ManagerContextSource;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup;
use ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig;
use ah_rest_server::manager_session::MANAGER_ROLE_LABEL;
use ah_rest_server::models::SessionStore;
use ah_rest_server::sdk_auth::SdkTokenIssuer;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tokio::task::JoinHandle;

/// The scripted Manager's answer to every question.
pub const MANAGER_ANSWER: &str =
    "SCRIPTED-MANAGER-ANSWER: the inbox order is Inbox-Prioritization.md's.";

/// How long a positive check waits for something that must happen.
pub const DUE: Duration = Duration::from_secs(20);

/// The running server.
pub struct AskServer {
    /// The main port's base URL (`http://127.0.0.1:<port>`).
    pub base: String,
    /// The session listener's base URL.
    pub session_base: String,
    pub sdk_tokens: Arc<SdkTokenIssuer>,
    pub session_store: Arc<dyn SessionStore>,
    pub db: Arc<ah_local_db::Database>,
    /// The scripted Manager: what it was asked, in order.
    pub llm: Arc<ScriptedManagerLlm>,
    pub http: reqwest::Client,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for AskServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A response's status and JSON body (a non-JSON body as a string).
pub type Answer = (StatusCode, Value);

impl AskServer {
    /// Start the server, bound on its main port and its session listener,
    /// with the scripted Manager answering every question.
    pub async fn start() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let seed_root = temp.path().join("manager-workspace");
        std::fs::create_dir_all(&seed_root).expect("the Manager's workspace");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            // Where the Manager's prompts come from. Only the role prompt is
            // read: the scripted model stands in for the session the seed
            // would start.
            manager_spawn: Some(ManagerSpawnConfig {
                seed: Arc::new(ManagerContextSource {
                    root: seed_root,
                    context: ManagerContextConfig::default(),
                    role_prompt: "MANAGER-ROLE-PROMPT".into(),
                    window: JournalWindow::default(),
                }),
                workdir: temp.path().join("manager-sessions"),
                feed_state: temp.path().join("manager-feeds"),
            }),
            ..ServerConfig::default()
        };
        let slot = config.manager_evaluation.clone();
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let sdk_tokens = Arc::clone(&state.sdk_tokens);
        let session_store = Arc::clone(&state.session_store);
        let db = Arc::clone(&state.db);
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the session listener");
        let session_base = format!("http://{}", listener.local_addr().expect("listener addr"));
        let bound = bound.with_session_listener(listener);
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let http = reqwest::Client::new();
        let healthz = format!("{base}/api/v1/healthz");
        let deadline = tokio::time::Instant::now() + DUE;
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

        let llm = Arc::new(
            ScriptedManagerLlm::new().with(ManagerSituation::ChannelMessage, MANAGER_ANSWER),
        );
        slot.install(ManagerEvaluationSetup::new(llm.clone()));
        Self {
            base,
            session_base,
            sdk_tokens,
            session_store,
            db,
            llm,
            http,
            handle,
            _temp: temp,
        }
    }

    /// A live session of an ordinary agent (not the Manager's) and its
    /// capability token, as the executor launches one.
    pub async fn agent_session(&self) -> (String, String) {
        let session = self.running_session(&RestHarness::sample_task_request()).await;
        let token = self.sdk_tokens.mint_session_capability_token(&session, &[]).expect("mint");
        (session, token)
    }

    /// A live session the server launched as the Manager's (its execution
    /// contract names the Manager as its caller), and its token.
    pub async fn manager_session(&self) -> (String, String) {
        let mut request = RestHarness::sample_task_request();
        request.labels.insert(MANAGER_ROLE_LABEL.into(), "evaluation".into());
        let session = self.running_session(&request).await;
        ah_rest_server::test_harness::record_manager_launch(
            self.db.as_ref(),
            &session,
            "evaluation",
        )
        .await
        .expect("record the Manager's launch contract");
        let token = self.sdk_tokens.mint_session_capability_token(&session, &[]).expect("mint");
        (session, token)
    }

    async fn running_session(&self, request: &ah_rest_api_contract::CreateTaskRequest) -> String {
        let id = self
            .session_store
            .create_session(request)
            .await
            .expect("create a session")
            .pop()
            .expect("a session id");
        let mut session =
            self.session_store.get_session(&id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        self.session_store.update_session(&id, &session).await.expect("run it");
        id
    }

    /// Append `event` to `session`'s events, as its recorder would.
    pub async fn append(&self, session: &str, event: SessionEvent) {
        self.session_store
            .add_session_event(session, event)
            .await
            .expect("append an event");
    }

    /// End `session`'s turn after it said `last`: what a Manager session does
    /// once it has posted its reply.
    pub async fn end_turn(&self, session: &str, last: &str) {
        self.append(session, SessionEvent::thought(last.into(), None, now_ms())).await;
        self.append(
            session,
            SessionEvent::session_awaiting_input("claude-stop-hook", now_ms()),
        )
        .await;
    }

    /// A request to `base` + `/api/v1` + `path`, with the session token
    /// `token` when given (the operator's requests carry none: a single-user
    /// server takes a request without a credential as the tenant-zero
    /// owner's).
    pub async fn call(
        &self,
        base: &str,
        token: Option<&str>,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Answer {
        let mut request = self.http.request(method.clone(), format!("{base}/api/v1{path}"));
        if let Some(token) = token {
            request = request.header("authorization", format!("AhSessionToken {token}"));
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response =
            request.send().await.unwrap_or_else(|error| panic!("{method} {path}: {error}"));
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// The operator's request on the main port.
    pub async fn operator(&self, method: Method, path: &str, body: Option<&Value>) -> Answer {
        self.call(&self.base, None, method, path, body).await
    }

    /// A session's request on the session listener, with its token.
    pub async fn session(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Answer {
        self.call(&self.session_base, Some(token), method, path, body).await
    }

    /// The conversation `id`'s turns once one of them is the Manager's (the
    /// scripted reply), read by the operator.
    pub async fn answered(&self, id: &str) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + DUE;
        loop {
            let (status, body) = self
                .operator(
                    Method::GET,
                    &format!("/manager/conversations/{id}/turns"),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "turns of {id}: {body}");
            let turns = body["items"].as_array().cloned().unwrap_or_default();
            if turns
                .iter()
                .any(|turn| turn["author"] != "operator" && turn["author"] != "agent")
            {
                return turns;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{id} got no answer: {body}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The ids of the conversations the operator's list shows with `query`.
    pub async fn listed(&self, query: &str) -> Vec<String> {
        let (status, body) = self
            .operator(Method::GET, &format!("/manager/conversations{query}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "list {query}: {body}");
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("an id").to_string())
            .collect()
    }

    /// The session ids of the operator's inbox items.
    pub async fn inbox_sessions(&self) -> Vec<String> {
        let (status, body) = self.operator(Method::GET, "/inbox", None).await;
        assert_eq!(status, StatusCode::OK, "inbox: {body}");
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|item| item["session"]["id"].as_str().map(str::to_string))
            .collect()
    }
}

pub fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now")
}
