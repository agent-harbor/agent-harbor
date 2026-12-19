// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS10 end-to-end tests of the daemon's endpoint brokers
//! (`specs/Sensitive-Data-Sources.md` § "Authenticated endpoints as
//! implemented (SDS10)").
//!
//! Everything here is the production code path, wired as the daemon wires
//! it: a real server (`Server::with_state` over `DefaultServerDependencies`
//! and a real SQLite database) on loopback TCP; real session rows; the
//! session capability environment minted by `SessionCapabilities::environment`
//! (the executor's own call, which starts the brokers); the endpoint
//! credential sealed in a real fixture vault and resolved by
//! `VaultEndpointCredentials`; the hash-chained audit log read back through
//! the human-UI audit route; the Approval Bus answered through the human-UI
//! endpoint-approval routes; and a test-owned PostgreSQL cluster that
//! requires SCRAM passwords (`ah_endpoint_broker::test_support::PgCluster`),
//! queried with the real `psql`.
//!
//! Mock justification: the history master key comes from `FixedKeys`, a key
//! source holding a constant key, instead of the production loader, because
//! the loader would read or create a key in this host's real OS credential
//! store; no history is read here. Every account, password and row is an
//! invented fixture, and the vault lives in a temporary directory.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_config_types::data_sources::DataAccessPolicy;
use ah_domain_types::{
    AccountLineageReason, AgentChoice, AgentSoftware, AgentSoftwareBuild, SessionAccountAffinity,
};
use ah_endpoint_broker::test_support::{PgCluster, RoleAuth};
use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, SymmetricKey, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{SessionCapabilities, UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    endpoint_brokers::{EndpointBrokers, SharedEndpointCredentials, VaultEndpointCredentials},
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The upstream role's password, sealed in the fixture vault: the
/// credential that must never reach a session.
const PASSWORD: &str = "fixture-upstream-password-sds10-daemon";
const VAULT_PASSPHRASE: &str = "fixture-vault-passphrase-sds10";
const ENDPOINT: &str = "endpoint:analytics-db";
const URL_ENV: &str = "AH_ENDPOINT_ANALYTICS_DB_URL";
const ACCOUNT_A: &str = "fixture-account-a";
const ACCOUNT_B: &str = "fixture-account-b";

#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5A; 32]))
    }
}

struct Daemon {
    base: String,
    /// The daemon's session listener (the token-only port sandboxes reach).
    session_base: String,
    ui_auth: Arc<UiAuth>,
    db: Arc<ah_local_db::Database>,
    session_store: Arc<dyn ah_rest_server::models::SessionStore>,
    capabilities: SessionCapabilities,
    brokers: Arc<EndpointBrokers>,
    handle: JoinHandle<()>,
    _cluster: PgCluster,
    _temp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// The user's configuration: the endpoint offered to agents, restricted to
/// account A, admitting `SELECT` statements and asking a human for the rest.
fn policy(port: u16, credential: &str) -> DataAccessPolicy {
    DataAccessPolicy::from_resolved(&json!({
        "data-sources": {
            ENDPOINT: {
                "protocol": "postgres",
                "upstream": format!("postgres://scram_reader@127.0.0.1:{port}/analytics"),
                "credential": credential,
                "agent-access": "granted",
                "allowed-accounts": [format!("claude:{ACCOUNT_A}")],
                "allowed-operations": ["SELECT *"],
                "allow-dynamic": true,
                "read-budget": { "rows-per-hour": 1000 }
            }
        }
    }))
    .expect("the fixture policy resolves")
}

/// A vault in `dir` holding the upstream password as the service credential
/// `analytics-readonly`, sealed the way `ah credentials add --service` does.
fn seal_fixture_vault(dir: &std::path::Path) {
    let mut vault = ah_vault::Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the fixture vault");
    let payload = json!({
        "name": "analytics-readonly",
        "service": "postgres",
        "kind": "api_key",
        "secret": PASSWORD,
    });
    vault
        .seal_service_credential(
            "analytics-readonly",
            "postgres",
            &serde_json::to_vec(&payload).unwrap(),
        )
        .expect("seal the fixture credential");
    vault.lock();
}

async fn start_daemon(credential: &str, approval_timeout: Duration) -> Daemon {
    let cluster = PgCluster::start(None);
    cluster.create_role("scram_reader", PASSWORD, RoleAuth::Scram);
    cluster.admin("postgres", "CREATE DATABASE analytics;");
    cluster.admin(
        "analytics",
        "CREATE TABLE metrics (id int PRIMARY KEY, name text);\n\
         INSERT INTO metrics VALUES (1, 'alpha'), (2, 'beta');\n\
         GRANT SELECT ON metrics TO scram_reader;\n",
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let vault_dir = temp.path().join("credentials");
    std::fs::create_dir_all(&vault_dir).unwrap();
    seal_fixture_vault(&vault_dir);
    let credentials: SharedEndpointCredentials = Arc::new(VaultEndpointCredentials::new(
        vault_dir,
        Some(VAULT_PASSPHRASE.to_string()),
    ));
    let policy = policy(cluster.port(), credential);
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        data_access_policy: policy.clone(),
        endpoint_credentials: Some(credentials.clone()),
        endpoint_approval_timeout: approval_timeout,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = Arc::new(FixedKeys);
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens: Arc<SdkTokenIssuer> = Arc::clone(&state.sdk_tokens);
    let db = Arc::clone(&state.db);
    let session_store = Arc::clone(&state.session_store);
    // The executor's wiring (`dependencies.rs`): brokers over the daemon's
    // token issuer, session store, database and policy, parking approvals
    // on the bridge the human-UI routes answer.
    let brokers = Arc::new(
        EndpointBrokers::new(
            Arc::clone(&sdk_tokens),
            Arc::clone(&session_store),
            Arc::clone(&db),
            policy.clone(),
            Some(credentials),
            state.data_access.endpoint_approvals().clone(),
        )
        .with_approval_timeout(approval_timeout),
    );
    let capabilities = SessionCapabilities::new(Arc::clone(&sdk_tokens), None)
        .with_data_access_policy(policy)
        .with_endpoint_brokers(Arc::clone(&brokers));
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let session_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the session listener");
    let session_base = format!(
        "http://{}",
        session_listener.local_addr().expect("session listener addr")
    );
    let bound = bound.with_session_listener(session_listener);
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
    Daemon {
        base,
        session_base,
        ui_auth,
        db,
        session_store,
        capabilities,
        brokers,
        handle,
        _cluster: cluster,
        _temp: temp,
    }
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS10 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds10-fixture-branch".to_string()),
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

impl Daemon {
    fn rows(&self) -> ah_local_db::SessionStore {
        ah_local_db::SessionStore::for_database(&self.db, &TenantContext::default())
    }

    /// A live session bound to `account` (on Anthropic) under a repository
    /// policy that permits both fixture accounts.
    async fn session(&self, account: &str) -> String {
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
            ..Default::default()
        };
        affinity.bind(
            account,
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1_000,
        );
        assert!(self.rows().record_account_affinity(&id, &affinity).await.expect("affinity"));
        id
    }

    /// The launch environment the executor gives `session` for `grant`.
    fn launch_env(&self, session: &str, grant: &[&str]) -> HashMap<String, String> {
        let grant: Vec<String> = grant.iter().map(|s| s.to_string()).collect();
        self.capabilities
            .environment(session, &grant)
            .expect("the launch environment")
            .into_iter()
            .collect()
    }

    fn ui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("GUI token")
    }

    async fn endpoint_records(&self) -> Vec<Value> {
        let response = reqwest::Client::new()
            .get(format!(
                "{}/api/v1/audit/data-sources?verify=true&limit=1000",
                self.base
            ))
            .header(
                header::AUTHORIZATION,
                format!("AhUiToken {}", self.ui_token()),
            )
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
            .filter(|record| record["verb"] == "data-source.endpoint")
            .cloned()
            .collect()
    }

    async fn end(&self, session: &str) {
        let mut record = self.session_store.get_session(session).await.unwrap().unwrap();
        record.session.status = SessionStatus::Completed;
        self.session_store.update_session(session, &record).await.unwrap();
    }
}

struct Psql {
    status: bool,
    stdout: String,
    stderr: String,
}

async fn psql(url: &str, token: &str, sql: &str) -> Psql {
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new("psql")
            .arg(url)
            .args(["-X", "-w", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c", sql])
            .env("PGPASSWORD", token)
            .env("PGCONNECT_TIMEOUT", "10")
            .env_remove("PGOPTIONS")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("psql finished")
    .expect("run psql (the development shell provides it)");
    Psql {
        status: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
    }
}

/// The milestone's daemon-side contract: a granted session gets a
/// secret-free URL, reads through it, and refuses writes; the endpoint
/// joins its governing set on first use, which pins its account; every
/// statement is in the verified audit chain, without the credential or the
/// statement's literals.
#[tokio::test(flavor = "multi_thread")]
async fn test_endpoint_broker_daemon_reads_governs_and_audits() {
    let daemon = start_daemon("vault:analytics-readonly", Duration::from_secs(5)).await;
    let session = daemon.session(ACCOUNT_A).await;
    let env = daemon.launch_env(&session, &[ENDPOINT]);
    let url = env.get(URL_ENV).expect("the session gets the endpoint URL").clone();
    let token = env.get("AH_SESSION_TOKEN").expect("the session token").clone();
    assert!(
        url.starts_with("postgres://127.0.0.1:") && url.ends_with("/analytics"),
        "{url}"
    );
    for (key, value) in &env {
        assert!(!value.contains(PASSWORD), "{key} carries the credential");
    }
    let grant: Vec<String> = serde_json::from_str(&env["AH_DATA_SOURCE_GRANT"]).unwrap();
    assert_eq!(grant, vec![ENDPOINT.to_string()]);

    // Nothing joins the governing set before the first statement.
    assert!(
        daemon
            .rows()
            .get(&session)
            .await
            .unwrap()
            .unwrap()
            .governing_data_sources
            .is_empty()
    );
    let read = psql(
        &url,
        &token,
        "SELECT string_agg(name, ',' ORDER BY id) FROM metrics WHERE id < 3",
    )
    .await;
    assert!(read.status, "{}", read.stderr);
    assert_eq!(read.stdout, "alpha,beta");
    let write = psql(&url, &token, "UPDATE metrics SET name = 'planted'").await;
    assert!(!write.status);
    assert!(write.stderr.contains("read-only"), "{}", write.stderr);

    // The endpoint joined the governing set and pins the session's account.
    let row = daemon.rows().get(&session).await.unwrap().unwrap();
    assert_eq!(row.governing_data_sources.len(), 1);
    assert_eq!(row.governing_data_sources[0].source, ENDPOINT);
    assert_eq!(
        row.governing_data_sources[0].allowed_accounts,
        Some(vec![format!("claude:{ACCOUNT_A}")])
    );
    let refused = daemon
        .rows()
        .record_account_switch(
            &session,
            ACCOUNT_B,
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            2_000,
        )
        .await
        .expect_err("the endpoint's governance refuses B");
    assert!(
        refused.to_string().contains("disjoint-data-source-policy"),
        "{refused}"
    );

    // The audit chain verifies and holds every decision, never the
    // credential or a literal.
    let records = daemon.endpoint_records().await;
    let text = serde_json::to_string(&records).unwrap();
    assert!(!text.contains(PASSWORD), "the audit holds the credential");
    assert!(!text.contains("planted"), "a literal reached the audit");
    assert!(text.contains("UPDATE metrics SET name = ?"), "{text}");
    assert!(text.contains(&session), "the records name the session");
    assert!(records.iter().any(|r| r["decision"] == "deny"), "{text}");
    assert!(records.iter().any(|r| r["decision"] == "allow"), "{text}");
}

/// The broker admits only its own live session's token: another session's
/// token, a token without the endpoint, and the token of a session that has
/// ended are refused, and a session whose launch does not grant the endpoint
/// gets no broker and no URL.
#[tokio::test(flavor = "multi_thread")]
async fn test_an_endpoint_broker_admits_only_its_live_session() {
    let daemon = start_daemon("vault:analytics-readonly", Duration::from_secs(5)).await;
    let owner = daemon.session(ACCOUNT_A).await;
    let other = daemon.session(ACCOUNT_A).await;
    let owner_env = daemon.launch_env(&owner, &[ENDPOINT]);
    let url = owner_env[URL_ENV].clone();
    // A session not granted the endpoint: no URL, no broker.
    let ungranted_env = daemon.launch_env(&other, &[]);
    assert!(!ungranted_env.contains_key(URL_ENV));
    assert_eq!(daemon.brokers.sessions(), vec![owner.clone()]);
    let ungranted = psql(&url, &ungranted_env["AH_SESSION_TOKEN"], "SELECT 1").await;
    assert!(!ungranted.status);
    assert!(
        ungranted.stderr.contains("another session"),
        "{}",
        ungranted.stderr
    );
    // The other session, granted the endpoint, still cannot use the owner's
    // broker.
    let other_env = daemon.launch_env(&other, &[ENDPOINT]);
    let crossed = psql(&url, &other_env["AH_SESSION_TOKEN"], "SELECT 1").await;
    assert!(!crossed.status);
    assert!(
        crossed.stderr.contains("another session"),
        "{}",
        crossed.stderr
    );
    let own = psql(&url, &owner_env["AH_SESSION_TOKEN"], "SELECT 1").await;
    assert!(own.status, "{}", own.stderr);
    daemon.end(&owner).await;
    let ended = psql(&url, &owner_env["AH_SESSION_TOKEN"], "SELECT 1").await;
    assert!(!ended.status);
    assert!(ended.stderr.contains("ended"), "{}", ended.stderr);
    assert!(
        daemon
            .rows()
            .get(&other)
            .await
            .unwrap()
            .unwrap()
            .governing_data_sources
            .is_empty(),
        "a refused session joined nothing"
    );
}

/// A session bound to an account the endpoint does not allow cannot use
/// it, and nothing joins its governing set; a launch whose endpoint
/// credential is not in the vault fails rather than start without it.
#[tokio::test(flavor = "multi_thread")]
async fn test_an_endpoint_outside_the_sessions_accounts_fails_closed() {
    let daemon = start_daemon("vault:analytics-readonly", Duration::from_secs(5)).await;
    let session = daemon.session(ACCOUNT_B).await;
    let env = daemon.launch_env(&session, &[ENDPOINT]);
    let refused = psql(&env[URL_ENV], &env["AH_SESSION_TOKEN"], "SELECT 1").await;
    assert!(!refused.status);
    assert!(
        refused.stderr.contains("disjoint-data-source-policy")
            || refused.stderr.contains("outside"),
        "{}",
        refused.stderr
    );
    assert!(
        daemon
            .rows()
            .get(&session)
            .await
            .unwrap()
            .unwrap()
            .governing_data_sources
            .is_empty()
    );

    let missing = start_daemon("vault:not-in-the-vault", Duration::from_secs(5)).await;
    let session = missing.session(ACCOUNT_A).await;
    let error = missing
        .capabilities
        .environment(&session, &[ENDPOINT.to_string()])
        .expect_err("the launch fails");
    assert!(error.to_string().contains("not-in-the-vault"), "{error}");
}

/// An operation outside the allowlist parks on the Approval Bus; a human
/// UI lists and approves it (and only a human UI can: the session's own
/// token is refused on the daemon's port and on its session listener, for
/// listing and for answering, its own pending request included, and the
/// WebUI cookie answers only from the WebUI's own page); a write on the
/// read-only endpoint is refused without asking anyone; an unanswered
/// request is refused when the timeout passes.
#[tokio::test(flavor = "multi_thread")]
async fn test_endpoint_dynamic_operations_go_through_the_approval_bus() {
    let daemon = start_daemon("vault:analytics-readonly", Duration::from_secs(2)).await;
    let session = daemon.session(ACCOUNT_A).await;
    let env = daemon.launch_env(&session, &[ENDPOINT]);
    let url = env[URL_ENV].clone();
    let token = env["AH_SESSION_TOKEN"].clone();
    let approvals = format!(
        "{}/api/v1/sessions/{session}/endpoint-approvals",
        daemon.base
    );
    let http = reqwest::Client::new();

    // The session's own token cannot reach the approval routes.
    let response = http
        .get(&approvals)
        .header(header::AUTHORIZATION, format!("AhSessionToken {token}"))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "{}",
        response.status()
    );
    let response = http.get(&approvals).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "no credential");
    // Nor answer one, on the daemon's port or on the token-only session
    // listener its sandbox reaches; refused before any route (a route would
    // answer 404 for an unknown request).
    let on_listener = format!(
        "{}/api/v1/sessions/{session}/endpoint-approvals",
        daemon.session_base
    );
    for base in [&approvals, &on_listener] {
        let listed = http
            .get(base.as_str())
            .header(header::AUTHORIZATION, format!("AhSessionToken {token}"))
            .send()
            .await
            .unwrap();
        let answered = http
            .post(format!("{base}/1/decision"))
            .header(header::AUTHORIZATION, format!("AhSessionToken {token}"))
            .json(&json!({"decision": {"action": "allow"}}))
            .send()
            .await
            .unwrap();
        for (what, status) in [("list", listed.status()), ("answer", answered.status())] {
            assert!(
                matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
                "{base}: the session token could {what}: {status}"
            );
        }
    }
    // The WebUI cookie answers only from the WebUI's own page (SDS5's
    // Sec-Fetch-Site rule for state-changing requests).
    let code = daemon.ui_auth.mint(UiCredentialKind::LoginCode).expect("login code");
    let cookie = format!(
        "ah_ui_session={}",
        daemon
            .ui_auth
            .exchange_login_code(&code)
            .await
            .expect("exchange")
            .expect("a WebUI session")
            .0
    );
    for (site, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        // Marked cross-site or same-site by the browser: refused before the
        // route by the server's Origin check (specs/REST-Service/API.md
        // § Security and Tenancy).
        (Some("cross-site"), StatusCode::FORBIDDEN),
        (Some("same-site"), StatusCode::FORBIDDEN),
        // Past authentication: no such request.
        (Some("same-origin"), StatusCode::NOT_FOUND),
    ] {
        let mut request = http
            .post(format!("{approvals}/1/decision"))
            .header(header::COOKIE, &cookie)
            .json(&json!({"decision": {"action": "allow"}}));
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        let status = request.send().await.unwrap().status();
        assert_eq!(status, expected, "cookie with sec-fetch-site {site:?}");
    }

    // A write on this read-only endpoint is refused at once: no approval
    // can lift read-only, so no human is asked.
    let write = psql(&url, &token, "UPDATE metrics SET name = 'planted'").await;
    assert!(!write.status);
    assert!(write.stderr.contains("read-only"), "{}", write.stderr);
    let list: Value = http
        .get(&approvals)
        .header(
            header::AUTHORIZATION,
            format!("AhUiToken {}", daemon.ui_token()),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"], json!([]), "a write was parked for approval");

    // A pending request, approved by a human.
    let query = {
        let (url, token) = (url.clone(), token.clone());
        tokio::spawn(async move { psql(&url, &token, "TABLE metrics").await })
    };
    let ui = daemon.ui_token();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let pending = loop {
        let list: Value = http
            .get(&approvals)
            .header(header::AUTHORIZATION, format!("AhUiToken {ui}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(item) = list["items"].as_array().and_then(|items| items.first()).cloned() {
            break item;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no request appeared"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(pending["operation"], "TABLE metrics");
    assert_eq!(pending["source"], ENDPOINT);
    assert_eq!(pending["readOnly"], true);
    let id = pending["id"].as_u64().unwrap();
    // The session's own token cannot answer its pending request; it stays
    // pending for the human.
    let self_approved = http
        .post(format!("{approvals}/{id}/decision"))
        .header(header::AUTHORIZATION, format!("AhSessionToken {token}"))
        .json(&json!({"decision": {"action": "allow-for-session"}}))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            self_approved.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "{}",
        self_approved.status()
    );
    let still: Value = http
        .get(&approvals)
        .header(header::AUTHORIZATION, format!("AhUiToken {ui}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["items"][0]["id"], pending["id"], "{still}");
    let decided = http
        .post(format!("{approvals}/{id}/decision"))
        .header(header::AUTHORIZATION, format!("AhUiToken {ui}"))
        .json(&json!({"decision": {"action": "allow"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(decided.status(), StatusCode::OK);
    let out = query.await.unwrap();
    assert!(out.status, "{}", out.stderr);
    assert!(out.stdout.contains("alpha"));

    // Nobody answers: refused after the timeout.
    let started = std::time::Instant::now();
    let unanswered = psql(&url, &token, "TABLE metrics").await;
    assert!(!unanswered.status, "an unanswered request ran");
    assert!(
        unanswered.stderr.contains("in time"),
        "{}",
        unanswered.stderr
    );
    assert!(started.elapsed() >= Duration::from_secs(2));
    let records = daemon.endpoint_records().await;
    let text = serde_json::to_string(&records).unwrap();
    assert!(text.contains("approval-timed-out"), "{text}");
    assert!(text.contains("\"approved\""), "{text}");
}
