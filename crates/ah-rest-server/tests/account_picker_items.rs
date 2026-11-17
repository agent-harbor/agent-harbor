// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/account-picker` and the account of a launch
//! (`specs/REST-Service/API.md` § "Account Picker Items" and § "Create Task /
//! Session: the account of a launch"; `specs/Credentials-Management.md`
//! ACCP-AREQ1 and ACCP-AREQ2; milestone M13 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database) is served on loopback TCP and driven with plain HTTP.
//! Its credential registry is a real `accounts.toml` written with
//! `ah_credentials::storage`; its windows and credential facts are written with
//! the real `AccountLimitStore` through a **second, independently opened
//! database** on the same file, which stands in for the `llm-api-proxy`
//! process (as in `account_limits_api.rs`); sessions and their account
//! affinity are written with the real session stores; the repository policy is
//! a real configuration fragment of the `config_fragments` table.
//!
//! # Mocks
//!
//! None. Every account, device, token and credential here is an invented
//! fixture. UI credentials are minted from the server's own `UiAuth` store, the
//! one the control socket mints into.
//!
//! # What is computed where
//!
//! The expected headroom, reset and plan of every account are literals
//! computed in this file from the windows and facts it stores (a window at 36%
//! used is 0.64 left), never from the handler's output; the fixture holds one
//! account of each disabled reason, one that is enabled and one with no
//! reading. The launch tests post real task requests to the real handler
//! (`create_task_from_body`); the server is the read-only dependency set, which
//! starts no task execution, so what a launch carries into the agent's command
//! line is covered by the executor's own test
//! (`task_executor_launch_args_carry_the_account_choice`), which parses the
//! arguments with the real launcher.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::{
    CredentialFacts, CredentialKindFact, LimitProvider, LimitSource, ObservationId, ResetBasis,
    SignedInState, WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use ah_credentials::{Account, AccountStatus, CredentialsConfig, types::AccountRegistry};
use ah_domain_types::{AgentSoftware, SessionAccountAffinity};
use ah_local_db::{
    AccountLimitStore, ConfigFragmentsStore, DEFAULT_TENANT_ID, Database, FragmentScope,
    NewConfigFragment, PoolConfig, SessionStore, TenantContext, test_insert_minimal_session_row,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use failure_log::FailureLog;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The API key of the server: with REST authentication configured, a request
/// without a credential is `401`.
const API_KEY: &str = "m13-invented-operator-api-key";

/// The device the "proxy" observes from.
const PROXY_DEVICE: &str = "dev-m13-proxy-fixture";

/// The repository of the launch whose policy the `repo` query names.
const REPO_URL: &str = "https://git.example.invalid/acme/app.git";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    db: Arc<Database>,
    /// When the fixture rows were written.
    seeded_at_ms: i64,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn auth(&self) -> String {
        format!(
            "AhUiToken {}",
            self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint GUI token")
        )
    }

    async fn get(&self, path: &str, authorization: Option<&str>) -> (StatusCode, Value) {
        let mut request = reqwest::Client::new().get(format!("{}{path}", self.base));
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn picker(&self, query: &str) -> Value {
        let (status, body) = self
            .get(
                &format!("/api/v1/account-picker?{query}"),
                Some(&self.auth()),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        body
    }
}

/// The registry: seven Claude accounts and one Codex account (which never
/// appears in a Claude picker).
async fn seed_registry(credentials: &CredentialsConfig) {
    let mut registry = AccountRegistry::new();
    for name in ["ok", "quiet", "capped", "denied", "signedout", "current"] {
        registry.add_account(Account::new(name.to_string(), AgentSoftware::Claude));
    }
    let mut inactive = Account::new("inactive".to_string(), AgentSoftware::Claude);
    inactive.status = AccountStatus::Inactive;
    registry.add_account(inactive);
    registry.add_account(Account::new("other".to_string(), AgentSoftware::Codex));
    ah_credentials::storage::save_registry(credentials, &registry)
        .await
        .expect("write the fixture registry");
}

async fn record_window(
    db: &Database,
    account: &str,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: f64,
    reset_at_ms: i64,
    observed_at_ms: i64,
) {
    let (agent, provider) = match account.split_once(':') {
        Some(("codex", _)) => ("codex", LimitProvider::OpenAiChatgpt),
        _ => ("claude", LimitProvider::Anthropic),
    };
    let observation = WindowObservation {
        values: WindowValues {
            account_id: account.into(),
            agent: agent.into(),
            limit_provider: provider,
            window_kind: kind,
            scope: String::new(),
            label: Some(format!("{kind} window")),
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms: Some(reset_at_ms),
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: PROXY_DEVICE.into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    };
    AccountLimitStore::new(db.pool())
        .record_observation(DEFAULT_TENANT_ID, &observation, None, now_ms())
        .await
        .expect("record a window from the proxy connection");
}

async fn record_facts(
    db: &Database,
    account: &str,
    signed_in: SignedInState,
    plan: &str,
    now: i64,
) {
    AccountLimitStore::new(db.pool())
        .upsert_credential_facts(
            DEFAULT_TENANT_ID,
            &CredentialFacts {
                account_id: account.into(),
                device_id: PROXY_DEVICE.into(),
                signed_in,
                credential_kind: Some(CredentialKindFact::RotatingToken),
                access_expires_at_ms: Some(now + 8 * HOUR_MS),
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some(plan.into()),
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: now - MINUTE_MS,
                source: LimitSource::CredentialMetadata,
                observation_id: ObservationId::generate(now - MINUTE_MS),
            },
            now,
        )
        .await
        .expect("seed credential facts");
}

/// The fixture's windows and facts. `ok` is at 36% of its 5-hour window (64%
/// left, resets in two hours) and 10% of its weekly one (so the 5-hour window
/// binds); `capped` is at its 5-hour limit for another 12 minutes and 45
/// seconds; `quiet` has no reading at all.
async fn seed_store(db: &Database, now: i64) {
    let observed = now - MINUTE_MS;
    record_window(
        db,
        "claude:ok",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        36.0,
        now + 2 * HOUR_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:ok",
        WindowKind::Weekly,
        WindowStatus::Ok,
        10.0,
        now + 3 * DAY_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:current",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        10.0,
        now + 3 * HOUR_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:denied",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        20.0,
        now + 3 * HOUR_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:signedout",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        5.0,
        now + 3 * HOUR_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:inactive",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        5.0,
        now + 3 * HOUR_MS,
        observed,
    )
    .await;
    record_window(
        db,
        "claude:capped",
        WindowKind::Rolling5h,
        WindowStatus::Limited,
        100.0,
        now + 12 * MINUTE_MS + 45_000,
        observed,
    )
    .await;
    record_window(
        db,
        "codex:other",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        1.0,
        now + 3 * HOUR_MS,
        observed,
    )
    .await;
    record_facts(db, "claude:ok", SignedInState::SignedIn, "pro", now).await;
    record_facts(db, "claude:signedout", SignedInState::SignedOut, "pro", now).await;
}

fn launch_request(workspace: &std::path::Path, settings: Value) -> Value {
    let mut agent_settings = json!({ "model": "sonnet" });
    for (key, value) in settings.as_object().expect("an object of settings") {
        agent_settings[key] = value.clone();
    }
    json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": agent_settings }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
    })
}

/// A session of the server's own store (the default tenant's), launched with
/// `settings` on its agent entry.
async fn create_session(sessions: &SessionFixture, settings: Value) -> String {
    let workspace = tempfile::tempdir().expect("workspace");
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(launch_request(workspace.path(), settings)).expect("a task request");
    sessions
        .create(&request)
        .await
        .expect("create a session")
        .pop()
        .expect("a session id")
}

/// The server's session store, kept from its state.
struct SessionFixture {
    store: Arc<dyn ah_rest_server::models::SessionStore>,
}

impl SessionFixture {
    async fn create(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        self.store.create_session(request).await
    }
}

async fn start_server() -> (RunningServer, SessionFixture) {
    let temp = tempfile::tempdir().expect("tempdir");
    let credentials = CredentialsConfig {
        storage_path: Some(temp.path().join("credentials")),
        ..CredentialsConfig::default()
    };
    seed_registry(&credentials).await;
    let database_path = temp.path().join("daemon.sqlite");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: database_path.to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        credential_registry: Some(credentials),
        api_key: Some(API_KEY.to_string()),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    // The "proxy process": its own database handle on the migrated file.
    let proxy_db = Database::open_sqlite_path(&database_path, &PoolConfig::default())
        .await
        .expect("open the proxy's connection");
    let seeded_at_ms = now_ms();
    seed_store(&proxy_db, seeded_at_ms).await;

    let db = Arc::clone(&state.db);
    let ui_auth = Arc::clone(&state.ui_auth);
    let sessions = SessionFixture {
        store: Arc::clone(&state.session_store),
    };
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
    (
        RunningServer {
            base,
            ui_auth,
            db,
            seeded_at_ms,
            handle,
            _temp: temp,
        },
        sessions,
    )
}

fn names(items: &Value) -> Vec<String> {
    items["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .map(|account| account["account"].as_str().expect("account").to_string())
        .collect()
}

fn item<'a>(items: &'a Value, account: &str) -> &'a Value {
    items["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|item| item["account"] == account)
        .unwrap_or_else(|| panic!("{account} is listed"))
}

fn assert_close(value: &Value, expected: f64, what: &str) {
    let actual = value.as_f64().unwrap_or_else(|| panic!("{what}: {value} is not a number"));
    assert!(
        (actual - expected).abs() < 1e-9,
        "{what}: {actual} != {expected}"
    );
}

/// ACCP-AREQ1: the Auto strategies first, then every account of the agent with
/// the figures of its windows, and the reason an account cannot be chosen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_picker_items_list_the_strategies_and_every_account_of_the_agent_with_its_figures()
{
    let mut log = FailureLog::new("account-picker", "items");
    let (server, _sessions) = start_server().await;
    let items = server.picker("agent=claude").await;
    log.record(format_args!("{items:#}"));

    assert_eq!(items["agent"], "claude");
    assert_eq!(items["pinned"], false);
    let strategies: Vec<(&str, &str, bool)> = items["strategies"]
        .as_array()
        .expect("strategies")
        .iter()
        .map(|s| {
            (
                s["name"].as_str().expect("name"),
                s["title"].as_str().expect("title"),
                s["default"].as_bool().expect("default"),
            )
        })
        .collect();
    assert_eq!(
        strategies,
        [
            ("balanced", "Balanced (default)", true),
            ("highest-limit", "Highest limit", false),
            ("round-robin", "Round robin", false),
        ]
    );
    for strategy in items["strategies"].as_array().expect("strategies") {
        assert!(
            strategy["description"].as_str().is_some_and(|text| !text.is_empty()),
            "each strategy has its one-line description: {strategy}"
        );
    }

    // Every Claude account of the registry, and no other agent's.
    let mut listed = names(&items);
    listed.sort();
    assert_eq!(
        listed,
        [
            "capped",
            "current",
            "denied",
            "inactive",
            "ok",
            "quiet",
            "signedout"
        ],
        "an account of another agent never appears"
    );
    // In the order of the account limits page.
    let (status, limits) =
        server.get("/api/v1/account-limits?agent=claude", Some(&server.auth())).await;
    assert_eq!(status, StatusCode::OK, "{limits}");
    let limits_order: Vec<String> = limits["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .map(|account| account["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(
        names(&items),
        limits_order,
        "the picker lists the limits page's order"
    );

    // The account with a reading: 36% used is 0.64 left, of the 5-hour window
    // (the weekly one has more left), resetting when the stored window does.
    let ok = item(&items, "ok");
    assert_eq!(ok["plan"], "Pro", "the plan the stored facts state");
    assert_eq!(ok["current"], false);
    assert_eq!(
        ok["disabled"],
        Value::Null,
        "an account the operator can choose"
    );
    assert_eq!(ok["headroom"]["window"], "5h");
    assert_close(&ok["headroom"]["remainingFraction"], 0.64, "ok headroom");
    assert_eq!(ok["resetsAtMs"], server.seeded_at_ms + 2 * HOUR_MS);

    // No reading: null, never a guess.
    let quiet = item(&items, "quiet");
    assert_eq!(quiet["headroom"], Value::Null);
    assert_eq!(quiet["resetsAtMs"], Value::Null);
    assert_eq!(quiet["disabled"], Value::Null, "no reading is not a reason");

    // At its limit: disabled with the reason and when it resets.
    let capped = item(&items, "capped");
    assert_close(
        &capped["headroom"]["remainingFraction"],
        0.0,
        "capped headroom",
    );
    assert_eq!(capped["disabled"]["reason"], "limited");
    assert_eq!(
        capped["disabled"]["untilMs"],
        server.seeded_at_ms + 12 * MINUTE_MS + 45_000
    );
    assert_eq!(capped["disabled"]["message"], "5-hour limit, resets in 12m");
    assert_eq!(capped["resetsAtMs"], capped["disabled"]["untilMs"]);

    // Signed out (the facts) and inactive (the registry).
    assert_eq!(
        item(&items, "signedout")["disabled"]["reason"],
        "unavailable"
    );
    assert_eq!(
        item(&items, "signedout")["disabled"]["message"],
        "signed out"
    );
    assert_eq!(
        item(&items, "inactive")["disabled"]["reason"],
        "unavailable"
    );
    assert_eq!(item(&items, "inactive")["disabled"]["message"], "inactive");

    // Without a session or a repository nothing but the agent's own limits and
    // status count: the policy-denied account of the next test is enabled.
    assert_eq!(item(&items, "denied")["disabled"], Value::Null);
    assert_eq!(item(&items, "current")["current"], false);

    // The other agent's picker lists its own account.
    let codex = server.picker("agent=codex").await;
    assert_eq!(names(&codex), ["other"]);
    log.record(format_args!("{codex:#}"));
}

/// A session adds its account (`current`), its repository policy (`policy`) and
/// whether it was launched with a named account (`pinned`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_picker_items_of_a_session_mark_its_account_apply_its_policy_and_say_whether_it_is_pinned()
 {
    let mut log = FailureLog::new("account-picker", "session");
    let (server, sessions) = start_server().await;
    let unpinned = create_session(&sessions, json!({})).await;
    let pinned = create_session(&sessions, json!({ "account": "work" })).await;

    // The unpinned session runs on `current` and its policy admits every
    // Claude account but `denied`.
    let tenant = TenantContext::default();
    let affinity = SessionAccountAffinity {
        associated_account: Some("current".into()),
        associated_provider: Some("anthropic".into()),
        effective_allowed_accounts: Some(
            ["ok", "quiet", "capped", "signedout", "inactive", "current"]
                .map(String::from)
                .to_vec(),
        ),
        ..SessionAccountAffinity::default()
    };
    assert!(
        SessionStore::for_database(server.db.as_ref(), &tenant)
            .record_account_affinity(&unpinned, &affinity)
            .await
            .expect("record the session's account affinity"),
        "the session row holds the affinity"
    );

    let items = server.picker(&format!("agent=claude&sessionId={unpinned}")).await;
    log.record(format_args!("{items:#}"));
    assert_eq!(items["pinned"], false);
    let current = item(&items, "current");
    assert_eq!(current["current"], true);
    assert_eq!(current["disabled"]["reason"], "current");
    let denied = item(&items, "denied");
    assert_eq!(denied["disabled"]["reason"], "policy");
    assert_eq!(denied["current"], false);
    // The other reasons stand as before, and `ok` is still choosable.
    assert_eq!(item(&items, "capped")["disabled"]["reason"], "limited");
    assert_eq!(
        item(&items, "signedout")["disabled"]["reason"],
        "unavailable"
    );
    assert_eq!(item(&items, "ok")["disabled"], Value::Null);

    // A session launched with a named account says so.
    let items = server.picker(&format!("agent=claude&sessionId={pinned}")).await;
    assert_eq!(items["pinned"], true);
}

/// `repo`: a launch with no session yet is judged by the repository's policy,
/// read from the server's configuration; without it nothing is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_picker_items_of_a_repository_apply_the_policy_a_launch_is_judged_by() {
    let mut log = FailureLog::new("account-picker", "repo");
    let (server, _sessions) = start_server().await;
    ConfigFragmentsStore::for_database(server.db.as_ref())
        .upsert_fragment(
            DEFAULT_TENANT_ID,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "account-picker-policy".to_string(),
                document: json!({ "repo": { "llm-policy": { "allowed-accounts": ["ok", "capped", "quiet"] } } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("store the organization's repository policy");

    let encoded = urlencoding::encode(REPO_URL);
    let items = server.picker(&format!("agent=claude&repo={encoded}")).await;
    log.record(format_args!("{items:#}"));
    // The accounts the policy names stay as the limits say; the others are
    // refused by the policy, which outranks a limit.
    assert_eq!(item(&items, "ok")["disabled"], Value::Null);
    assert_eq!(item(&items, "quiet")["disabled"], Value::Null);
    assert_eq!(item(&items, "capped")["disabled"]["reason"], "limited");
    assert_eq!(item(&items, "denied")["disabled"]["reason"], "policy");
    assert_eq!(item(&items, "current")["disabled"]["reason"], "policy");

    // The same server without the repository judges by nothing.
    let items = server.picker("agent=claude").await;
    assert_eq!(item(&items, "denied")["disabled"], Value::Null);
}

/// 400 without `agent` (or one that names no agent), 401 without credentials,
/// 404 for a session the caller may not see, and no item in any of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_picker_items_refuse_what_they_should() {
    let (server, sessions) = start_server().await;
    let auth = server.auth();

    for query in ["", "agent=", "agent=%20", "agent=not-an-agent"] {
        let (status, body) =
            server.get(&format!("/api/v1/account-picker?{query}"), Some(&auth)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query:?}: {body}");
        assert!(
            body.get("accounts").is_none(),
            "{query:?} returns no item: {body}"
        );
    }

    let (status, body) = server.get("/api/v1/account-picker?agent=claude", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential: {body}");
    assert!(
        body.get("accounts").is_none(),
        "no item without credentials: {body}"
    );
    let (status, _) = server
        .get(
            "/api/v1/account-picker?agent=claude",
            Some("ApiKey a-wrong-key"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a wrong API key");

    // Another organization's session, and one that does not exist: 404 and no
    // item. A session of the caller's own is served (the vacuity guard).
    let own = create_session(&sessions, json!({})).await;
    let foreign = "ses-m13-another-organizations";
    test_insert_minimal_session_row(server.db.pool(), foreign, "org-m13-someone-else")
        .await
        .expect("insert another organization's session row");
    let (status, _) = server
        .get(
            &format!("/api/v1/account-picker?agent=claude&sessionId={own}"),
            Some(&auth),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the caller's own session");
    for session in [foreign, "ses-m13-nobody"] {
        let (status, body) = server
            .get(
                &format!("/api/v1/account-picker?agent=claude&sessionId={session}"),
                Some(&auth),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{session}: {body}");
        assert!(
            body.get("accounts").is_none(),
            "{session} returns no item: {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// The account of a launch
// ---------------------------------------------------------------------------

async fn post_task(server: &RunningServer, body: &Value) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/tasks", server.base))
        .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
        .json(body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// How many sessions the server holds.
async fn session_count(server: &RunningServer) -> usize {
    let (status, body) = server.get("/api/v1/sessions", Some(&format!("ApiKey {API_KEY}"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"].as_array().map_or(0, Vec::len)
}

/// `agents[].settings.account` and `accountsStrategy` are honoured: a launch
/// naming an account, a served strategy, `auto` (the alias of `balanced`) or
/// neither is created; one naming both for an agent, or a strategy the server
/// does not serve, is refused with `400` and launches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_picker_items_launch_names_an_account_or_a_strategy_and_never_both() {
    let mut log = FailureLog::new("account-picker", "launch");
    let (server, _sessions) = start_server().await;
    let workspace = tempfile::tempdir().expect("workspace");

    // Accepted: each is created, and exactly as the absence of the key is.
    let before = session_count(&server).await;
    let mut created = Vec::new();
    for (label, settings) in [
        ("neither", json!({})),
        ("an account", json!({ "account": "work" })),
        (
            "highest-limit",
            json!({ "accountsStrategy": "highest-limit" }),
        ),
        ("round-robin", json!({ "accountsStrategy": "round-robin" })),
        ("balanced", json!({ "accountsStrategy": "balanced" })),
        ("auto", json!({ "accountsStrategy": "auto" })),
    ] {
        let (status, body) = post_task(&server, &launch_request(workspace.path(), settings)).await;
        log.record(format_args!("{label}: {status} {body}"));
        assert_eq!(status, StatusCode::CREATED, "{label}: {body}");
        created.push(label);
    }
    assert_eq!(
        session_count(&server).await,
        before + created.len(),
        "each accepted launch created its session: {created:?}"
    );

    // Refused: nothing is launched.
    let before = session_count(&server).await;
    for (settings, needles) in [
        (
            json!({ "account": "work", "accountsStrategy": "round-robin" }),
            vec!["settings.account", "settings.accountsStrategy", "both"],
        ),
        (
            json!({ "accountsStrategy": "fastest" }),
            vec!["fastest", "balanced", "highest-limit", "round-robin"],
        ),
        (
            // A local-only strategy no picker lists and no server serves.
            json!({ "accountsStrategy": "default" }),
            vec!["balanced", "highest-limit", "round-robin"],
        ),
        (
            json!({ "account": "--no-sandbox" }),
            vec!["settings.account", "flag"],
        ),
        (json!({ "account": "" }), vec!["settings.account", "empty"]),
        (
            json!({ "accountsStrategy": 3 }),
            vec!["accountsStrategy", "string"],
        ),
    ] {
        let (status, body) =
            post_task(&server, &launch_request(workspace.path(), settings.clone())).await;
        log.record(format_args!("{settings}: {status} {body}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{settings}: {body}");
        let text = body.to_string();
        for needle in needles {
            assert!(
                text.contains(needle),
                "{settings}: the refusal says {needle:?}: {text}"
            );
        }
    }
    assert_eq!(
        session_count(&server).await,
        before,
        "a refused launch starts nothing"
    );

    // The second agent of a task is judged too (the choice is per entry).
    let mut two_agents = launch_request(workspace.path(), json!({}));
    two_agents["agents"] = json!([
        { "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet", "account": "work" } },
        { "type": "codex", "version": "latest", "count": 1, "settings": { "model": "gpt-5", "account": "a", "accountsStrategy": "round-robin" } },
    ]);
    let (status, body) = post_task(&server, &two_agents).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("agents[1]"),
        "names the entry: {body}"
    );
    assert_eq!(session_count(&server).await, before, "nothing is launched");
}
