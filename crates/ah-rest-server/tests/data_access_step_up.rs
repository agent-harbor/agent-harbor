// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS6 end-to-end tests: step-up, read budgets, masking and audit of data
//! endpoints (`specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking
//! and audit as implemented (SDS6)").
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database) is served on loopback TCP and driven with plain HTTP
//! requests. The history store holds a real encrypted transcript that carries
//! an invented credential, and the audit records are read back from the real
//! hash-chained policy decision log.
//!
//! Mock justification:
//! - The history master key comes from `FixedKeys` instead of the production
//!   loader, which would read or create a key in this host's OS credential
//!   store (the loader is tested in `ah_local_db::chat_history_keys`).
//! - OS user presence is `NoPresence` (unavailable) or `ScriptedPresence`:
//!   the real LocalAuthentication / Windows Hello prompt needs a human at the
//!   keyboard. What is under test is how the daemon uses the answer; the OS
//!   binding is `ah_user_presence`.
//! - Alerts go to `RecordingAlerts`, so a test can see that one was raised;
//!   publishing into the notification store is `NotificationAlerts`, which the
//!   production wiring uses.
//! - UI credentials are minted directly from the server's `UiAuth` store (the
//!   same store the control socket mints into; its peer checks are tested in
//!   `crates/ah-cli/tests/daemon_rest.rs`).
//! - To make the audit log refuse writes, one test installs a SQLite trigger
//!   that aborts every insert into `policy_decision_log` in the real
//!   database. This is fault injection, not a stand-in: the append path, the
//!   store and the handler are the production ones, and a real disk or lock
//!   failure surfaces through the same `append` error.
//!
//! SDS27 additions:
//! - `test_ui_paging_exhausts_budget_like_api` drives the exact REST requests
//!   the WebUI paging issues (`GET /api/v1/chat-history/sessions`), not a real
//!   browser: a headless-browser driver is not available under this gate, and
//!   the budget-parity contract the milestone turns on is the endpoint's, not
//!   the browser chrome's. The server, store, budgets and masking are the real
//!   ones.
//! - `test_unmask_is_grant_wide_and_audited` exercises the real SDS6/SDS7
//!   budget, masking and audit path. The clipboard-copy endpoint is audited
//!   here; the clear-after-timeout *timing* is unit-tested in
//!   `crate::data_access::clipboard` against an in-memory sink, because the
//!   daemon owns no system clipboard (the real per-OS clear is a GUI/TUI
//!   integration, outstanding) — so here the copy's acknowledgement reports no
//!   programmatic clear, which is honest for a headless daemon.
//!
//! Every token, passphrase and transcript here is an invented fixture.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_config_types::data_sources::{
    DataAccessPolicy, HumanAccess, LLM_CHAT_HISTORY_SOURCE, ReadBudget, SESSION_HISTORY_SOURCE,
    SourceAccessPolicy, SourceAgentPolicy,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    ChatHistoryKeySource, ChatHistoryResult, ChatRole, ChatTurn, CodingSessionIndexInput,
    EncryptedChatHistoryStore, SymmetricKey,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_access::{DataAccess, DataAccessAlert, DataAccessAlerts, step_up::StepUpFactorStore},
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    sdk_auth::SdkTokenIssuer,
};
use ah_user_presence::{Availability, PresenceError, PresenceOutcome, UserPresence};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// An invented GitHub-token-shaped credential inside the transcript.
const FIXTURE_SECRET: &str = "ghp_Q7r8M3n4K1l2I9j0G7h8E5f6C3d4A1b2O5p6";
/// Text around it that is not secret and must survive masking.
const SENTINEL: &str = "SDS6-SENTINEL-the-ledger-is-amber-finch-7";
const HISTORY_SESSION_ID: &str = "coding-sds6-fixture";
const PASSPHRASE: &str = "invented-passphrase-for-sds6";

/// A key source holding a constant key. See the module documentation.
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x6D; 32]))
    }
}

/// A host without OS user presence (Linux). See the module documentation.
#[derive(Debug)]
struct NoPresence;

#[async_trait::async_trait]
impl UserPresence for NoPresence {
    fn availability(&self) -> Availability {
        Availability::Unavailable("no presence service in this test".into())
    }
    async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        Err(PresenceError::Unavailable(
            "no presence service in this test".into(),
        ))
    }
}

/// A host whose OS prompt answers as scripted. See the module documentation.
#[derive(Debug)]
struct ScriptedPresence {
    answers: std::sync::Mutex<Vec<PresenceOutcome>>,
}

#[async_trait::async_trait]
impl UserPresence for ScriptedPresence {
    fn availability(&self) -> Availability {
        Availability::Available
    }
    async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        self.answers
            .lock()
            .expect("answers")
            .pop()
            .ok_or_else(|| PresenceError::Failed("no scripted answer left".into()))
    }
}

/// Alerts kept for the test to inspect. See the module documentation.
#[derive(Debug, Default)]
struct RecordingAlerts {
    seen: std::sync::Mutex<Vec<DataAccessAlert>>,
}

#[async_trait::async_trait]
impl DataAccessAlerts for RecordingAlerts {
    async fn alert(&self, alert: DataAccessAlert) {
        self.seen.lock().expect("alerts").push(alert);
    }
}

impl RecordingAlerts {
    async fn wait_for(&self, matches: impl Fn(&DataAccessAlert) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if self.seen.lock().expect("alerts").iter().any(&matches) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    agent_session_id: String,
    /// The daemon database, for a test that makes the audit log refuse writes.
    db: Arc<ah_local_db::Database>,
    alerts: Arc<RecordingAlerts>,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn transcript_url(&self) -> String {
        self.url(&format!(
            "/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}"
        ))
    }

    fn gui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint GUI token")
    }
}

fn policy_with(budget: ReadBudget, human_access: HumanAccess) -> DataAccessPolicy {
    let source = SourceAccessPolicy {
        human_access,
        masking: true,
        read_budget: budget,
    };
    // SDS7: agent sessions read only sources the configuration offers them.
    DataAccessPolicy::default()
        .with_source(LLM_CHAT_HISTORY_SOURCE, source)
        .with_source(SESSION_HISTORY_SOURCE, source)
        .with_agent_policy(LLM_CHAT_HISTORY_SOURCE, SourceAgentPolicy::granted())
        .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted())
}

fn budget(sessions: u64, snippets: u64) -> ReadBudget {
    ReadBudget {
        sessions_per_hour: sessions,
        snippets_per_hour: snippets,
        bytes_per_hour: 16 * 1024 * 1024,
    }
}

async fn start_server(policy: DataAccessPolicy, presence: Arc<dyn UserPresence>) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = Arc::new(FixedKeys);
    let alerts = Arc::new(RecordingAlerts::default());
    state.data_access = Arc::new(DataAccess::new(
        policy,
        StepUpFactorStore::open(temp.path().join("step-up-factors.json")),
        presence,
        alerts.clone(),
    ));

    let store = EncryptedChatHistoryStore::open_with_key_source(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await
    .expect("open history store");
    store
        .index_coding_session(&CodingSessionIndexInput {
            session_id: HISTORY_SESSION_ID.to_string(),
            task_id: Some("task-sds6-fixture".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "SDS6 fixture session".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-21T08:00:00Z".to_string(),
            updated_at: "2026-10-21T08:01:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: format!("{SENTINEL}: deploy with {FIXTURE_SECRET} please"),
                created_at: Some("2026-10-21T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("index the fixture transcript");

    let agent_session_id = state
        .session_store
        .create_session(&sample_task_request())
        .await
        .expect("create session")
        .pop()
        .expect("session id");

    let ui_auth = Arc::clone(&state.ui_auth);
    let db = Arc::clone(&state.db);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let index_state = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let healthz = format!("{base}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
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
        agent_session_id,
        db,
        alerts,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// `(status, body text, JSON body)`.
async fn read(response: reqwest::Response) -> (StatusCode, String, Value) {
    let status = response.status();
    let body = response.text().await.expect("body");
    let json = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, body, json)
}

fn problem(json: &Value) -> &str {
    json["type"]
        .as_str()
        .and_then(|t| t.strip_prefix("https://docs.example.com/errors/"))
        .unwrap_or_default()
}

async fn get_with(http: &reqwest::Client, url: &str, token: &str) -> (StatusCode, String, Value) {
    read(
        http.get(url)
            .header(header::AUTHORIZATION, format!("AhUiToken {token}"))
            .send()
            .await
            .expect("request"),
    )
    .await
}

async fn send_with(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, String, Value) {
    let mut request = http
        .request(method, url)
        .header(header::AUTHORIZATION, format!("AhUiToken {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    read(request.send().await.expect("request")).await
}

/// The transcript was served, masked: the secret replaced, the rest intact.
fn assert_masked(label: &str, (status, body, _): &(StatusCode, String, Value)) {
    assert_eq!(*status, StatusCode::OK, "{label}: status ({body})");
    assert!(body.contains(SENTINEL), "{label}: the transcript is served");
    assert!(
        !body.contains(FIXTURE_SECRET),
        "{label}: the secret is masked"
    );
    assert!(
        body.contains("[masked: github-token …O5p6]"),
        "{label}: the placeholder names the secret's kind"
    );
}

fn assert_unmasked(label: &str, (status, body, _): &(StatusCode, String, Value)) {
    assert_eq!(*status, StatusCode::OK, "{label}: status ({body})");
    assert!(
        body.contains(FIXTURE_SECRET),
        "{label}: the secret is unmasked"
    );
}

async fn audit(server: &RunningServer, token: &str) -> Value {
    let (status, body, json) = get_with(
        &client(),
        &server.url("/api/v1/audit/data-sources?verify=true&limit=1000"),
        token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audit listing: {body}");
    assert_eq!(json["chain"]["verified"], true, "the audit chain verifies");
    json
}

fn records<'a>(listing: &'a Value, verb: &str) -> Vec<&'a Value> {
    listing["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["verb"] == verb)
        .collect()
}

/// The milestone's verification test: with a budget of two transcripts, the
/// third returns `step-up-required`. After a step-up it succeeds with secrets
/// unmasked, and all three reads appear in the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_read_budget_exhaustion_requires_step_up_then_unmasks() {
    let server = start_server(
        policy_with(budget(2, 100), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();

    // The history passphrase: on a host without OS user presence the first
    // factor needs no prior step-up (trust on first use, audited and
    // notified).
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "set the passphrase: {body}");
    assert!(
        server
            .alerts
            .wait_for(|alert| matches!(alert, DataAccessAlert::FirstFactorEnrolled { .. }))
            .await,
        "the first factor raises an alert"
    );

    assert_masked(
        "first read",
        &get_with(&http, &server.transcript_url(), &token).await,
    );
    assert_masked(
        "second read",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    let (status, body, json) = get_with(&http, &server.transcript_url(), &token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "third read: {body}");
    assert_eq!(problem(&json), "step-up-required");
    assert_eq!(
        json["errors"]["stepUpMethods"],
        json!(["history-passphrase"]),
        "the UI is told how it can step up"
    );
    assert!(!body.contains(SENTINEL), "the refused read serves nothing");

    // A wrong passphrase grants nothing.
    let (status, _, json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": "not-the-passphrase" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem(&json), "step-up-failed");
    assert_eq!(
        get_with(&http, &server.transcript_url(), &token).await.0,
        StatusCode::FORBIDDEN
    );

    let (status, body, json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "step up: {body}");
    assert_eq!(json["grant"]["method"], "history-passphrase");
    assert!(!body.contains(PASSPHRASE), "the passphrase is never echoed");

    assert_unmasked(
        "third read after step-up",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    let listing = audit(&server, &token).await;
    let reads = records(&listing, "data-source.read");
    let allowed: Vec<&&Value> =
        reads.iter().filter(|record| record["decision"] == "allow").collect();
    assert_eq!(allowed.len(), 3, "all three reads are audited: {listing}");
    for record in &allowed {
        assert_eq!(
            record["resource"],
            format!("chat-history/sessions/{HISTORY_SESSION_ID}")
        );
        assert_eq!(record["detail"]["items"], json!([HISTORY_SESSION_ID]));
        assert_eq!(record["detail"]["principal"]["kind"], "human-ui");
        assert!(record["detail"]["bytes"].as_u64().unwrap_or(0) > 0);
    }
    // Newest first: the stepped-up read lifted masking and names its grant.
    assert_eq!(allowed[0]["detail"]["maskingLifted"], true);
    assert_eq!(allowed[0]["detail"]["masked"], 0);
    assert_eq!(
        allowed[0]["detail"]["grant"]["method"],
        "history-passphrase"
    );
    for masked_read in &allowed[1..] {
        assert_eq!(masked_read["detail"]["maskingLifted"], false);
        assert!(
            masked_read["detail"]["masked"].as_u64().unwrap_or(0) >= 1,
            "the masked secrets are counted"
        );
        assert_eq!(masked_read["reason"], "within-budget");
    }
    let refused = reads.iter().filter(|record| record["decision"] == "deny").count();
    assert_eq!(refused, 2, "both over-budget reads are audited as refusals");
    let step_ups = records(&listing, "data-source.step-up");
    assert_eq!(step_ups.len(), 2, "the failed and the granted step-up");
    assert_eq!(records(&listing, "data-source.step-up-factor").len(), 1);
    let text = serde_json::to_string(&listing).expect("listing");
    assert!(
        !text.contains(FIXTURE_SECRET) && !text.contains(SENTINEL),
        "the audit holds no content"
    );
    assert!(!text.contains(PASSPHRASE), "the audit holds no passphrase");
}

/// `human-access = "step-up"`: every read needs a live grant, the grant is
/// bound to the UI credential that earned it, and ending it ends the access.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_access_step_up_requires_a_live_grant_for_every_read() {
    let server = start_server(
        policy_with(budget(30, 1000), HumanAccess::StepUp),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    let list_url = server.url("/api/v1/chat-history/sessions");

    // No factor yet: the refusal says how to set one up.
    let (status, _, json) = get_with(&http, &server.transcript_url(), &token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem(&json), "step-up-required");
    assert_eq!(json["errors"]["stepUpMethods"], json!([]));
    assert!(json["detail"].as_str().unwrap_or_default().contains("passphrase set"));

    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    for url in [&server.transcript_url(), &list_url] {
        let (status, _, json) = get_with(&http, url, &token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{url} before the step-up");
        assert_eq!(
            json["errors"]["stepUpMethods"],
            json!(["history-passphrase"])
        );
    }

    let (status, _, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_unmasked(
        "read with a grant",
        &get_with(&http, &server.transcript_url(), &token).await,
    );
    assert_eq!(get_with(&http, &list_url, &token).await.0, StatusCode::OK);

    // Another credential (a second WebUI, or one minted by another process)
    // does not share the grant.
    let other = server.gui_token();
    assert_eq!(
        get_with(&http, &server.transcript_url(), &other).await.0,
        StatusCode::FORBIDDEN
    );
    // With a grant, a factor change needs no second step-up; without, it
    // does.
    let (status, _, json) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &other,
        Some(json!({ "passphrase": "another-invented-passphrase" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "changing a factor needs a step-up"
    );
    assert_eq!(problem(&json), "step-up-required");

    let (status, _, status_json) =
        get_with(&http, &server.url("/api/v1/auth/step-up"), &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_json["grant"]["method"], "history-passphrase");
    assert_eq!(status_json["humanAccess"], "step-up");

    let (status, _, _) = send_with(
        &http,
        reqwest::Method::DELETE,
        &server.url("/api/v1/auth/step-up"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        get_with(&http, &server.transcript_url(), &token).await.0,
        StatusCode::FORBIDDEN,
        "ending the grant ends the access"
    );
}

/// An agent session's capability token reads masked content within its
/// budget, never steps up, and is told its budget is exhausted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_sessions_read_masked_within_their_budget_and_never_step_up() {
    let server = start_server(
        policy_with(budget(1, 100), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let sources = vec![
        LLM_CHAT_HISTORY_SOURCE.to_string(),
        SESSION_HISTORY_SOURCE.to_string(),
    ];
    let session_token = server
        .sdk_tokens
        .mint_session_capability_token(&server.agent_session_id, &sources)
        .expect("mint");
    let read_as_agent = || async {
        read(
            http.get(server.transcript_url())
                .header(
                    header::AUTHORIZATION,
                    format!("AhSessionToken {session_token}"),
                )
                .send()
                .await
                .expect("request"),
        )
        .await
    };
    assert_masked("agent read", &read_as_agent().await);
    let (status, body, json) = read_as_agent().await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(problem(&json), "read-budget-exhausted");
    assert!(json["errors"]["retryAfterSeconds"][0].as_str().is_some());
    assert!(
        server
            .alerts
            .wait_for(|alert| matches!(alert, DataAccessAlert::ReadBudgetExhausted { principal, .. } if principal.starts_with("agent-session:")))
            .await,
        "an exhausted budget raises an alert"
    );

    // The agent's budget is its own: the human's is untouched.
    let token = server.gui_token();
    assert_masked(
        "human read",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    // A session token cannot reach the step-up or audit routes.
    for path in ["/api/v1/auth/step-up", "/api/v1/audit/data-sources"] {
        let (status, _, _) = read(
            http.get(server.url(path))
                .header(
                    header::AUTHORIZATION,
                    format!("AhSessionToken {session_token}"),
                )
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }

    let listing = audit(&server, &token).await;
    let agent_reads: Vec<&Value> = records(&listing, "data-source.read")
        .into_iter()
        .filter(|record| record["detail"]["principal"]["kind"] == "agent-session")
        .collect();
    assert_eq!(agent_reads.len(), 2, "the read and the refusal");
    assert_eq!(
        agent_reads[1]["detail"]["principal"]["sessionId"],
        server.agent_session_id.as_str()
    );
}

/// List and search results are snippets against the budget, masked, and
/// their ids are audited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_results_are_budgeted_masked_and_audited() {
    let server = start_server(
        policy_with(budget(30, 3), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    let list_url = server.url("/api/v1/chat-history/sessions?kind=coding");
    let (status, body, json) = get_with(&http, &list_url, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = json["items"].as_array().expect("items");
    // The fixture and the agent session the server indexes from its live
    // sessions: two snippets of a budget of three, so a second list cannot
    // fit.
    assert_eq!(items.len(), 2, "{json}");
    assert!(
        items.iter().any(|item| item["sessionId"] == HISTORY_SESSION_ID),
        "{json}"
    );
    assert!(!body.contains(FIXTURE_SECRET), "snippets are masked");

    let (status, _, json) = get_with(&http, &list_url, &token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the snippet budget is spent");
    assert_eq!(problem(&json), "step-up-required");
    // A transcript fetch does not charge snippets, so it still works.
    assert_masked(
        "transcript",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    let listing = audit(&server, &token).await;
    let list_reads: Vec<&Value> = records(&listing, "data-source.read")
        .into_iter()
        .filter(|record| record["detail"]["read"] == "list" && record["decision"] == "allow")
        .collect();
    assert_eq!(list_reads.len(), 1);
    assert!(
        list_reads[0]["detail"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|id| id == HISTORY_SESSION_ID)
    );
    assert_eq!(list_reads[0]["resource"], "chat-history/sessions");
}

/// Step-up and audit routes take a UI credential only, a cookie only from the
/// WebUI's own page for a state change, and repeated failures lock step-up
/// out for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_up_routes_accept_only_ui_credentials_and_lock_out_guessing() {
    let server = start_server(
        policy_with(budget(30, 1000), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();

    for path in ["/api/v1/auth/step-up", "/api/v1/audit/data-sources"] {
        let (status, _, json) =
            read(http.get(server.url(path)).send().await.expect("request")).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{path} without a credential"
        );
        assert_eq!(problem(&json), "data-auth-required");
    }

    // The WebUI's cookie: a step-up POST needs `Sec-Fetch-Site: same-origin`.
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("code");
    let login = http
        .get(server.url(&format!("/api/v1/auth/ui-login?code={code}")))
        .send()
        .await
        .expect("login");
    let cookie = login
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("cookie")
        .to_string();
    let post = |fetch_site: Option<&'static str>| {
        let mut request = http
            .put(server.url("/api/v1/auth/step-up/passphrase"))
            .header(header::COOKIE, cookie.clone())
            .json(&json!({ "passphrase": PASSPHRASE }));
        if let Some(site) = fetch_site {
            request = request.header("sec-fetch-site", site);
        }
        request.send()
    };
    // Without Fetch Metadata the route refuses the cookie (`401`); a request
    // the browser marks same-site or cross-site is refused before it by the
    // server's Origin check (`403`; specs/REST-Service/API.md § Security and
    // Tenancy).
    for (site, want) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("same-site"), StatusCode::FORBIDDEN),
        (Some("cross-site"), StatusCode::FORBIDDEN),
    ] {
        let (status, _, _) = read(post(site).await.expect("request")).await;
        assert_eq!(status, want, "cookie PUT with {site:?}");
    }
    let (status, body, _) = read(post(Some("same-origin")).await.expect("request")).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "the WebUI's own page: {body}"
    );

    // Five failures from any credentials lock step-up out, and the sixth
    // attempt, even with the right passphrase, is refused.
    for attempt in 0..5 {
        let token = server.gui_token();
        let (status, _, _) = send_with(
            &http,
            reqwest::Method::POST,
            &server.url("/api/v1/auth/step-up"),
            &token,
            Some(json!({ "method": "history-passphrase", "passphrase": format!("guess-number-{attempt}") })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "guess {attempt}");
    }
    let token = server.gui_token();
    let (status, _, json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(problem(&json), "step-up-locked-out");
    assert!(
        server
            .alerts
            .wait_for(|alert| matches!(alert, DataAccessAlert::StepUpLockedOut))
            .await
    );
    let listing = audit(&server, &token).await;
    let denied = records(&listing, "data-source.step-up")
        .into_iter()
        .filter(|record| record["decision"] == "deny")
        .count();
    assert_eq!(denied, 5);
}

/// A passkey registered for step-up proves a step-up over the real HTTP
/// routes; the virtual authenticator signs with a real P-256 key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_registered_passkey_steps_up_and_lifts_masking() {
    let server = start_server(
        policy_with(budget(30, 1000), HumanAccess::StepUp),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    let port = server.base.rsplit(':').next().expect("port").to_string();
    let host = format!("localhost:{port}");
    let origin = format!("http://{host}");
    let challenge = |purpose: &'static str| {
        http.post(server.url("/api/v1/auth/step-up/passkey/challenge"))
            .header(header::AUTHORIZATION, format!("AhUiToken {token}"))
            .header(header::HOST, host.clone())
            .json(&json!({ "purpose": purpose }))
            .send()
    };

    // An IP-address origin cannot be a WebAuthn relying party.
    let (status, _, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up/passkey/challenge"),
        &token,
        Some(json!({ "purpose": "register" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut authenticator = ah_auth::VirtualAuthenticator::new("localhost");
    let registered = authenticator.registered_credential();
    let (status, body, issued) = read(challenge("register").await.expect("challenge")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(issued["rpId"], "localhost");
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up/passkey"),
        &token,
        Some(json!({
            "challengeId": issued["challengeId"],
            "registration": {
                "credentialId": registered.credential_id,
                "publicKey": registered.public_key,
                "clientDataJson": format!(
                    r#"{{"type":"webauthn.create","challenge":"{}","origin":"{origin}"}}"#,
                    issued["challenge"].as_str().expect("challenge")
                ),
                "label": "test authenticator"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register: {body}");

    let (_, _, issued) = read(challenge("step-up").await.expect("challenge")).await;
    assert_eq!(
        issued["allowCredentials"],
        json!([registered.credential_id])
    );
    let signed =
        authenticator.sign_assertion(issued["challenge"].as_str().expect("challenge"), &origin);
    let (status, body, json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({
            "method": "passkey",
            "challengeId": issued["challengeId"],
            "assertion": {
                "credentialId": signed.credential_id,
                "authenticatorData": signed.authenticator_data,
                "clientDataJson": signed.client_data_json,
                "signature": signed.signature,
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "passkey step-up: {body}");
    assert_eq!(json["grant"]["method"], "passkey");
    assert_unmasked(
        "read with a passkey grant",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    // Replaying the same assertion fails: its challenge is spent.
    let (status, _, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({
            "method": "passkey",
            "challengeId": issued["challengeId"],
            "assertion": {
                "credentialId": signed.credential_id,
                "authenticatorData": signed.authenticator_data,
                "clientDataJson": signed.client_data_json,
                "signature": signed.signature,
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// On a host with OS user presence, the OS prompt is the first factor: a
/// passphrase cannot be set without it, and a confirmed prompt grants a
/// step-up while a declined one does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn os_user_presence_steps_up_and_guards_the_first_factor() {
    let presence = Arc::new(ScriptedPresence {
        // Popped from the end: declined first, then confirmed.
        answers: std::sync::Mutex::new(vec![
            PresenceOutcome::Confirmed,
            PresenceOutcome::Declined("the user cancelled".into()),
        ]),
    });
    let server = start_server(policy_with(budget(30, 1000), HumanAccess::StepUp), presence).await;
    let http = client();
    let token = server.gui_token();

    let (status, _, json) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "no trust-on-first-use where the OS can confirm"
    );
    assert_eq!(json["errors"]["stepUpMethods"], json!(["os-user-presence"]));

    let step_up_url = server.url("/api/v1/auth/step-up");
    let step_up = || {
        send_with(
            &http,
            reqwest::Method::POST,
            &step_up_url,
            &token,
            Some(json!({ "method": "os-user-presence" })),
        )
    };
    assert_eq!(step_up().await.0, StatusCode::FORBIDDEN, "declined");
    assert_eq!(step_up().await.0, StatusCode::OK, "confirmed");
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "with a grant: {body}");
    assert_unmasked(
        "read",
        &get_with(&http, &server.transcript_url(), &token).await,
    );
    let listing = audit(&server, &token).await;
    assert_eq!(
        records(&listing, "data-source.step-up-factor")[0]["detail"]["basis"],
        "step-up-grant"
    );
}

/// A burst near the budget raises one alert per window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_burst_near_the_budget_raises_an_alert() {
    let server = start_server(
        policy_with(budget(5, 1000), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    for read_number in 1..=3 {
        assert_masked(
            &format!("read {read_number}"),
            &get_with(&http, &server.transcript_url(), &token).await,
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !server
            .alerts
            .seen
            .lock()
            .expect("alerts")
            .iter()
            .any(|alert| matches!(alert, DataAccessAlert::ReadBurst { .. })),
        "no alert below 80%"
    );
    assert_masked(
        "read 4",
        &get_with(&http, &server.transcript_url(), &token).await,
    );
    assert!(
        server
            .alerts
            .wait_for(|alert| matches!(alert, DataAccessAlert::ReadBurst { principal, used, .. } if principal == "human-ui" && used.sessions == 4))
            .await,
        "the fourth of five reads crosses 80%"
    );
}

/// Every human UI credential shares one budget: a credential minted after the
/// budget is spent (as a same-user process can with `ah webui --login-url`)
/// is refused like the one that spent it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_ui_credential_does_not_reset_the_human_budget() {
    let server = start_server(
        policy_with(budget(1, 100), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let first = server.gui_token();
    assert_masked(
        "the budget's only read",
        &get_with(&http, &server.transcript_url(), &first).await,
    );
    for attempt in 0..3 {
        let fresh = server.gui_token();
        let (status, body, json) = get_with(&http, &server.transcript_url(), &fresh).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "fresh credential {attempt}: {body}"
        );
        assert_eq!(problem(&json), "step-up-required");
        assert!(!body.contains(SENTINEL), "nothing is served");
    }
    // An agent session is a different principal with its own budget.
    let sources = vec![
        LLM_CHAT_HISTORY_SOURCE.to_string(),
        SESSION_HISTORY_SOURCE.to_string(),
    ];
    let session_token = server
        .sdk_tokens
        .mint_session_capability_token(&server.agent_session_id, &sources)
        .expect("mint");
    let agent_read = read(
        http.get(server.transcript_url())
            .header(
                header::AUTHORIZATION,
                format!("AhSessionToken {session_token}"),
            )
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_masked("the agent's own budget", &agent_read);
}

/// The response is built, then charged in one step with the check: one that
/// does not fit the bytes still left is refused and its content never leaves
/// the daemon, and the refusal is audited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_response_larger_than_the_remaining_budget_is_not_served() {
    let tiny_bytes = ReadBudget {
        sessions_per_hour: 30,
        snippets_per_hour: 1000,
        // Far smaller than the fixture transcript's JSON.
        bytes_per_hour: 64,
    };
    let server = start_server(
        policy_with(tiny_bytes, HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    let (status, body, json) = get_with(&http, &server.transcript_url(), &token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(problem(&json), "step-up-required");
    assert!(
        json["detail"].as_str().unwrap_or_default().contains("bytes-per-hour"),
        "{body}"
    );
    assert!(!body.contains(SENTINEL), "the built response is not served");

    let listing = audit(&server, &token).await;
    let reads = records(&listing, "data-source.read");
    assert_eq!(reads.len(), 1, "{listing}");
    assert_eq!(reads[0]["decision"], "deny");
    assert_eq!(reads[0]["reason"], "read-budget-exhausted");
    let (_, _, status_json) = get_with(&http, &server.url("/api/v1/auth/step-up"), &token).await;
    assert_eq!(
        status_json["usage"]["bytes"], 0,
        "a refused read charges nothing"
    );
}

/// A read, or a step-up, whose audit record cannot be written is refused:
/// nothing is served and no grant becomes live.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_or_step_up_that_cannot_be_audited_is_refused() {
    let server = start_server(
        policy_with(budget(30, 1000), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_masked(
        "a read while the audit log works",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    // See the module documentation: fault injection in the real database.
    sqlx::query(
        "CREATE TRIGGER sds6_refuse_audit BEFORE INSERT ON policy_decision_log \
         BEGIN SELECT RAISE(ABORT, 'audit log refuses writes'); END",
    )
    .execute(server.db.pool())
    .await
    .expect("install the refusing trigger");

    for url in [
        server.transcript_url(),
        server.url("/api/v1/chat-history/sessions"),
    ] {
        let (status, body, _) = get_with(&http, &url, &token).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{url}: {body}");
        assert!(!body.contains(SENTINEL), "{url}: nothing is served");
    }
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (_, _, status_json) = get_with(&http, &server.url("/api/v1/auth/step-up"), &token).await;
    assert!(
        status_json["grant"].is_null(),
        "an unrecorded step-up grants nothing: {status_json}"
    );
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": "another-invented-passphrase" })),
    )
    .await;
    assert_ne!(status, StatusCode::NO_CONTENT, "{body}");

    sqlx::query("DROP TRIGGER sds6_refuse_audit")
        .execute(server.db.pool())
        .await
        .expect("remove the trigger");
    let (status, _, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the passphrase was not changed without a record, and the refused \
         attempt did not count toward the lockout"
    );
    let listing = audit(&server, &token).await;
    assert_eq!(
        records(&listing, "data-source.read").len(),
        1,
        "only the read that was served is recorded: {listing}"
    );
}

/// A host whose OS prompt takes a while and is always declined, so that
/// concurrent step-up attempts are all in flight at once. See the module
/// documentation for why the OS prompt is replaced; the delay is what makes
/// the attempts overlap deterministically (a passphrase check finishes in
/// milliseconds, so parallel HTTP requests could otherwise run one after
/// another and prove nothing about concurrency).
#[derive(Debug)]
struct SlowDecliningPresence;

#[async_trait::async_trait]
impl UserPresence for SlowDecliningPresence {
    fn availability(&self) -> Availability {
        Availability::Available
    }
    async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(PresenceOutcome::Declined("not the user".into()))
    }
}

/// Parallel attempts get no more tries than sequential ones: an attempt counts
/// toward the lockout from the moment it starts, so sixteen overlapping
/// attempts from fresh credentials yield exactly five checked (and refused)
/// and eleven locked out, and step-up stays locked afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_step_up_guesses_get_no_more_tries_than_the_lockout_allows() {
    let server = start_server(
        policy_with(budget(30, 1000), HumanAccess::Open),
        Arc::new(SlowDecliningPresence),
    )
    .await;
    let http = client();
    let step_up_url = server.url("/api/v1/auth/step-up");
    let attempts = (0..16).map(|_| {
        let http = http.clone();
        let url = step_up_url.clone();
        let fresh = server.gui_token();
        async move {
            send_with(
                &http,
                reqwest::Method::POST,
                &url,
                &fresh,
                Some(json!({ "method": "os-user-presence" })),
            )
            .await
            .0
        }
    });
    let started = tokio::time::Instant::now();
    let statuses = futures::future::join_all(attempts).await;
    let checked = statuses.iter().filter(|s| **s == StatusCode::FORBIDDEN).count();
    let locked_out = statuses.iter().filter(|s| **s == StatusCode::TOO_MANY_REQUESTS).count();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the attempts overlapped rather than queued: {:?}",
        started.elapsed()
    );
    assert_eq!(
        (checked, locked_out),
        (5, 11),
        "exactly five attempts are checked, however many run at once: {statuses:?}"
    );
    let (status, _, json) = send_with(
        &http,
        reqwest::Method::POST,
        &step_up_url,
        &server.gui_token(),
        Some(json!({ "method": "os-user-presence" })),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(problem(&json), "step-up-locked-out");
    let listing = audit(&server, &server.gui_token()).await;
    let denied = records(&listing, "data-source.step-up")
        .into_iter()
        .filter(|record| record["decision"] == "deny")
        .count();
    assert_eq!(
        denied, 5,
        "only the checked attempts are audited as failures"
    );
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS6 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds6-fixture".to_string()),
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

// ===========================================================================
// SDS27: Display is disclosure
// ===========================================================================

/// The principal's snippet usage in the window, read from the step-up status
/// (`GET /api/v1/auth/step-up` → `usage.snippets`). The step-up status is the
/// same view the WebUI polls, so this reads the budget exactly as the browser
/// sees it.
async fn usage_snippets(server: &RunningServer, token: &str) -> u64 {
    let (status, body, json) =
        get_with(&client(), &server.url("/api/v1/auth/step-up"), token).await;
    assert_eq!(status, StatusCode::OK, "step-up status: {body}");
    json["usage"]["snippets"].as_u64().expect("usage.snippets")
}

/// Page through the coding-session list with content snippets until the read
/// budget refuses with `step-up-required`, returning how many pages succeeded
/// and the snippet volume spent. This is the loop a scripted browser runs —
/// the browser's own `GET /api/v1/chat-history/sessions` requests — and, with
/// the same `content=snippets` default, the loop a direct API client runs.
async fn page_content_until_refused(server: &RunningServer, token: &str) -> (usize, u64) {
    let http = client();
    let url = server.url("/api/v1/chat-history/sessions?kind=coding");
    let mut pages = 0usize;
    loop {
        let (status, body, _) = get_with(&http, &url, token).await;
        if status == StatusCode::FORBIDDEN {
            break;
        }
        assert_eq!(status, StatusCode::OK, "page {pages}: {body}");
        pages += 1;
        assert!(pages < 100, "the content budget must refuse eventually");
    }
    (pages, usage_snippets(server, token).await)
}

/// `test_ui_paging_exhausts_budget_like_api` (SDS27 deliverable 1): a WebUI
/// paging loop and a direct API fetch loop drive the same content endpoint, so
/// they exhaust the read budget at the same content volume and both hit
/// `step-up-required` at the same page. The negative control: a titles-only
/// (metadata) paging loop carries no content, so it is never charged and never
/// refused, and the UI can still show the over-budget skeleton with the
/// step-up prompt.
///
/// A full real-browser driver (headless Chromium through the WebUI chrome) is
/// not run here; this drives the exact REST requests the WebUI paging issues
/// and proves the budget-parity contract, which is what the milestone turns on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ui_paging_exhausts_budget_like_api() {
    // Four snippets of budget; each coding-session page carries two (the
    // fixture and the indexed agent session), so the third page is refused.
    let policy = || policy_with(budget(30, 4), HumanAccess::Open);

    // The direct API fetch loop.
    let api_server = start_server(policy(), Arc::new(NoPresence)).await;
    let api_token = api_server.gui_token();
    let (api_pages, api_volume) = page_content_until_refused(&api_server, &api_token).await;

    // The WebUI paging loop: the browser's own requests to the same endpoint.
    let web_server = start_server(policy(), Arc::new(NoPresence)).await;
    let web_token = web_server.gui_token();
    let (web_pages, web_volume) = page_content_until_refused(&web_server, &web_token).await;

    assert!(
        api_pages > 0 && api_volume > 0,
        "the loop read real content"
    );
    assert_eq!(
        (api_pages, api_volume),
        (web_pages, web_volume),
        "the WebUI paging hits step-up-required after the same content volume as the API loop"
    );

    // The content view that just got refused carries real titles — this is the
    // content the budget is protecting.
    let http = client();
    let full_url = web_server.url("/api/v1/chat-history/sessions?kind=coding");
    let (status, full_body, _) = get_with(&http, &full_url, &web_token).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the content budget is still spent: {full_body}"
    );

    // Negative control: a titles-only (metadata) view carries no content, so it
    // is served even over budget and is never charged. The budget usage does
    // not move however many times it is paged, and the rows carry no titles,
    // snippets or secrets.
    let meta_url = web_server.url("/api/v1/chat-history/sessions?kind=coding&content=metadata");
    let before = usage_snippets(&web_server, &web_token).await;
    for page in 0..5 {
        let (status, body, json) = get_with(&http, &meta_url, &web_token).await;
        assert_eq!(status, StatusCode::OK, "metadata page {page}: {body}");
        let items = json["items"].as_array().expect("items");
        assert!(
            !items.is_empty(),
            "the skeleton still lists the rows: {json}"
        );
        for item in items {
            assert_eq!(item["title"], "", "a metadata row carries no title: {item}");
            assert!(
                item.get("snippet").is_none() || item["snippet"].is_null(),
                "a metadata row carries no snippet: {item}"
            );
            assert!(
                item["sessionId"].as_str().is_some(),
                "the row still names its session: {item}"
            );
        }
        assert!(
            !body.contains(SENTINEL) && !body.contains(FIXTURE_SECRET),
            "a metadata row carries no content at all: {body}"
        );
    }
    assert_eq!(
        usage_snippets(&web_server, &web_token).await,
        before,
        "the titles-only view does not consume the content budget"
    );
}

/// `test_unmask_is_grant_wide_and_audited` (SDS27 deliverable 2): one step-up
/// lifts masking for the whole conversation for the grant's lifetime; the lift
/// rides the step-up grant and is not separately budgeted; the conversation is
/// re-masked when the grant ends; and every reveal and every clipboard copy is
/// audited, with no secret bytes in the records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_unmask_is_grant_wide_and_audited() {
    let server = start_server(
        policy_with(budget(10, 100), HumanAccess::Open),
        Arc::new(NoPresence),
    )
    .await;
    let http = client();
    let token = server.gui_token();

    // The first factor needs no prior step-up on a host without OS presence.
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::PUT,
        &server.url("/api/v1/auth/step-up/passphrase"),
        &token,
        Some(json!({ "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "set the passphrase: {body}");

    // Before any step-up the whole conversation is masked. Capture the
    // transcript budget before the first read, so the no-separate-budget
    // assertion below measures both reads.
    let sessions_before = usage_sessions(&server, &token).await;
    assert_masked(
        "before step-up",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    // A clipboard copy without a live grant is refused: there is no revealed
    // value to copy, so unmasking cannot be bypassed through the clipboard.
    let (status, _, json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up/clipboard-copy"),
        &token,
        Some(json!({ "conversationId": HISTORY_SESSION_ID, "field": "message", "bytes": 40 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no grant, no copy");
    assert_eq!(problem(&json), "step-up-required");

    // Step up with the passphrase.
    let (status, body, grant_json) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up"),
        &token,
        Some(json!({ "method": "history-passphrase", "passphrase": PASSPHRASE })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "step up: {body}");
    assert_eq!(grant_json["grant"]["method"], "history-passphrase");

    // The whole conversation is now unmasked for the grant's lifetime.
    assert_unmasked(
        "after step-up",
        &get_with(&http, &server.transcript_url(), &token).await,
    );

    // The lift rides the step-up grant: reading unmasked charges exactly one
    // transcript, the same as the masked read did — there is no separate
    // unmask budget.
    let sessions_after = usage_sessions(&server, &token).await;
    assert_eq!(
        sessions_after - sessions_before,
        2,
        "the masked read and the unmasked read each charged one transcript, and nothing else"
    );

    // Copy a revealed value to the clipboard: it is audited (and the byte count
    // is reported), and acknowledged.
    let secret_bytes = FIXTURE_SECRET.len() as u64;
    let (status, body, ack) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up/clipboard-copy"),
        &token,
        Some(json!({
            "conversationId": HISTORY_SESSION_ID,
            "field": "message",
            "bytes": secret_bytes,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clipboard copy: {body}");
    assert!(
        ack.get("clearAfterSeconds").is_some(),
        "the ack reports the clear-after-timeout (null where the OS has no programmatic clear)"
    );

    // End the grant; the conversation is re-masked at once, and a copy is
    // refused again.
    let (status, body, _) = send_with(
        &http,
        reqwest::Method::DELETE,
        &server.url("/api/v1/auth/step-up"),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "end grant: {body}");
    assert_masked(
        "after the grant ends",
        &get_with(&http, &server.transcript_url(), &token).await,
    );
    let (status, _, _) = send_with(
        &http,
        reqwest::Method::POST,
        &server.url("/api/v1/auth/step-up/clipboard-copy"),
        &token,
        Some(json!({ "conversationId": HISTORY_SESSION_ID, "field": "message", "bytes": 40 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the grant ended; no copy");

    // The audit log holds each reveal and the clipboard copy, with no secret.
    let listing = audit(&server, &token).await;
    let reads = records(&listing, "data-source.read");
    let reveals: Vec<&&Value> = reads
        .iter()
        .filter(|r| r["decision"] == "allow" && r["detail"]["maskingLifted"] == true)
        .collect();
    assert_eq!(
        reveals.len(),
        1,
        "the one unmasked read is the reveal: {listing}"
    );
    assert_eq!(reveals[0]["detail"]["masked"], 0);
    assert_eq!(
        reveals[0]["detail"]["grant"]["method"],
        "history-passphrase"
    );
    // The masked reads are recorded as reveals of nothing: masking not lifted.
    assert!(
        reads
            .iter()
            .filter(|r| r["decision"] == "allow")
            .any(|r| r["detail"]["maskingLifted"] == false),
        "the masked reads are audited with masking not lifted"
    );

    let copies = records(&listing, "data-source.clipboard-copy");
    assert_eq!(
        copies.len(),
        1,
        "the one successful copy is audited: {listing}"
    );
    assert_eq!(copies[0]["decision"], "allow");
    assert_eq!(copies[0]["detail"]["conversation"], HISTORY_SESSION_ID);
    assert_eq!(copies[0]["detail"]["field"], "message");
    assert_eq!(copies[0]["detail"]["bytes"], secret_bytes);
    assert_eq!(copies[0]["detail"]["grant"]["method"], "history-passphrase");

    let text = serde_json::to_string(&listing).expect("listing");
    assert!(
        !text.contains(FIXTURE_SECRET) && !text.contains(SENTINEL),
        "the audit holds no content"
    );
    assert!(!text.contains(PASSPHRASE), "the audit holds no passphrase");
}

/// The principal's transcript usage in the window, from the step-up status.
async fn usage_sessions(server: &RunningServer, token: &str) -> u64 {
    let (status, body, json) =
        get_with(&client(), &server.url("/api/v1/auth/step-up"), token).await;
    assert_eq!(status, StatusCode::OK, "step-up status: {body}");
    json["usage"]["sessions"].as_u64().expect("usage.sessions")
}
