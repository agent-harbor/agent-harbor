// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real hub for the Manager's placement and tenancy tests (FM22,
//! `specs/Manager-Agent.md` FM-AREQ51): the production server over the
//! harness's `TestTaskController`, a Manager configured the way a daemon
//! configures it (`manager.agent`, where its sessions are made from,
//! `manager.executor`), executors enrolled the way the gateway leaves them,
//! and the REST calls a WebUI or CLI makes.
//!
//! Included with `#[path = "common/manager_hub.rs"] mod manager_hub;` by the
//! Manager hub tests; it needs the test's own `mod common;` for the harness.
//!
//! What stands in, and why: the runtime backend is `TestTaskController`,
//! which runs no agent (a test about where a Manager session is placed does
//! not need an agent to consume its prompt); an executor is a gateway lease,
//! an issued SVID and an advertised inventory in the database, which is what
//! a connected executor leaves, and nothing claims the work placed on it.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use ah_config_types::manager::ManagerContextConfig;
use ah_core::agent_selection::ManagerAgentChoice;
use ah_domain_types::AgentSoftware;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::{
    DEFAULT_CELL_ID, DEFAULT_TENANT_ID, Database, ExecutorFeaturesStore, ExecutorGatewayStore,
    HostedExecutorAssignmentStore, IssuedSvidRow, IssuedSvidStore, ServerNodeStore, TenantContext,
    TenantId,
};
use ah_manager_agent::seed::JournalWindow;
use ah_manager_agent::spawn::ManagerContextSource;
use ah_rest_server::config::{DeploymentMode, PlatformConfig, ServerConfig};
use ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig;
use ah_rest_server::manager_session::MANAGER_ROLE_LABEL;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde::Serialize;

use crate::common::rest_harness::RestHarness;

/// The secret the hub verifies tenant JWTs with.
pub const JWT_SECRET: &str = "manager-hub-secret-key-for-jwt-signing-do-not-use-in-production";

/// How long a positive check waits for something that must happen.
pub const DUE: Duration = Duration::from_secs(15);

/// The Manager's agent: one whose only mechanism is the fresh spawn.
pub fn manager_choice() -> ManagerAgentChoice {
    ManagerAgentChoice {
        agent: AgentSoftware::Codex,
        model: Some("gpt-5-codex".into()),
    }
}

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: String,
    roles: Vec<String>,
}

/// A tenant's bearer: its organization in the `org_id` claim, as the hosted
/// login issues one.
pub fn bearer(org_id: &str) -> String {
    bearer_as(org_id, &format!("user-of-{org_id}"), "operator")
}

/// A bearer of user `sub` of `org_id` holding `role`.
pub fn bearer_as(org_id: &str, sub: &str, role: &str) -> String {
    let claims = Claims {
        sub: sub.to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: org_id.to_string(),
        roles: vec![role.to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode the tenant's JWT")
}

/// The role prompt the Manager's seed starts with.
fn role_prompt() -> String {
    ah_lib_loader::AhLib::embedded()
        .agent_prompt("Manager-Agent")
        .expect("the embedded Manager role prompt")
}

/// A workspace root repository with one committed journal entry, made with
/// the `git` binary as an operator's would be.
pub fn journal_workspace(entry: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary workspace");
    let root = dir.path();
    let file = root.join(".ah/manager-journal/2026/11/2026-11-14T08-00-00Z-train.org");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, entry).unwrap();
    for args in [
        &["init", "-q", "-b", "latest"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "journal"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=Manager Test",
                "-c",
                "user.email=manager@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }
    dir
}

pub fn context_of(workspace: &tempfile::TempDir) -> Arc<ManagerContextSource> {
    Arc::new(ManagerContextSource {
        root: workspace.path().to_path_buf(),
        context: ManagerContextConfig::default(),
        role_prompt: role_prompt(),
        window: JournalWindow::default(),
    })
}

/// Commits a journal entry holding `entry` into the journal repository
/// `journal` (`<journal>/.ah/manager-journal/2026/11/<name>.org`), as a
/// Manager would.
pub fn commit_journal_entry(journal: &std::path::Path, name: &str, entry: &str) {
    let file = journal.join(format!(".ah/manager-journal/2026/11/{name}.org"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, entry).unwrap();
    for args in [&["add", "-A"][..], &["commit", "-q", "-m", "journal"]] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(journal)
            .args([
                "-c",
                "user.name=Manager Test",
                "-c",
                "user.email=manager@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }
}

/// What kind of server the hub is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// One organization, no sign-in, `byo_executor_enabled` (a self-hosted
    /// fleet hub: an unnamed task runs on the hub, a named executor places it).
    SingleUser,
    /// Many tenants, a bearer for each; no commercial platform, so a session
    /// runs on the hub's own backend.
    MultiTenant,
    /// Many tenants and the commercial platform with `byo_executor_enabled`:
    /// every session is placed on one of its organization's executors.
    Hosted,
}

/// What to start.
pub struct HubSpec {
    pub shape: Shape,
    /// `manager.agent` and where its sessions are made from; `false` starts a
    /// server with no Manager configuration at all.
    pub manager: bool,
    /// `manager.executor`.
    pub manager_executor: Option<String>,
    /// The executors enrolled, as (organization, executor id).
    pub executors: Vec<(String, String)>,
    /// The database to run on; the in-memory one when `None`.
    pub database: Option<Arc<Database>>,
    /// A single-user hub with REST authentication (a `jwt_secret`), so its
    /// bearers are validated and a Manager token is read as one; every request
    /// then carries a bearer.
    pub single_user_jwt: bool,
    /// Give the server a `recordings_dir` inside the hub's own temporary
    /// directory. A multi-tenant server keeps each user's preferences under
    /// it, and without one writes them to `.ah/` in the working directory,
    /// which for a test is the crate's source tree.
    pub recordings: bool,
    /// Resolve a caller's role as production does. Without it the harness
    /// resolves every caller as an owner, so a refusal by role is not seen.
    pub resolved_roles: bool,
}

impl HubSpec {
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            manager: true,
            manager_executor: None,
            executors: Vec::new(),
            database: None,
            single_user_jwt: false,
            recordings: false,
            resolved_roles: false,
        }
    }
}

/// How a request names its tenant.
pub enum Auth {
    /// A single-user hub: no credential.
    None,
    /// A multi-tenant harness hub: a JWT with the `org_id` claim.
    Jwt,
    /// The production hosted server: per organization, the bearer and the
    /// active team (`Authorization`, `X-AH-Tenant`, `X-AH-Team`).
    Hosted(std::collections::HashMap<String, (String, String)>),
}

/// A running hub.
pub struct Hub {
    /// The in-process harness, when the hub is one (the hosted PostgreSQL
    /// hub is served by the production server instead).
    pub harness: Option<RestHarness>,
    base: String,
    auth: Auth,
    pub client: reqwest::Client,
    /// The configuration the server started with (a clone: its Manager slots
    /// are shared handles), for a test that mints as the server does.
    pub server_config: Option<ServerConfig>,
    /// Where the server keeps each tenant's Manager feed state and journal
    /// (`<feed_state>/<tenant>/journal`), when the hub has a Manager.
    pub feed_state: Option<std::path::PathBuf>,
    /// Kept alive: the seed's workspace, the Manager's directory, fixtures.
    _keep: Vec<Box<dyn std::any::Any + Send>>,
}

impl Hub {
    pub async fn start(spec: HubSpec) -> Self {
        let workdir = tempfile::tempdir().expect("a directory outside any repository");
        let workspace =
            spec.manager.then(|| journal_workspace("* The release train left on time\n"));
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            api_key: None,
            deployment_mode: match spec.shape {
                Shape::SingleUser => DeploymentMode::SingleUser,
                Shape::MultiTenant | Shape::Hosted => DeploymentMode::MultiTenant,
            },
            ..ServerConfig::default()
        };
        match spec.shape {
            Shape::SingleUser => {
                config.platform = PlatformConfig {
                    byo_executor_enabled: true,
                    ..PlatformConfig::default()
                };
                if spec.single_user_jwt {
                    config.jwt_secret = Some(JWT_SECRET.to_string());
                }
            }
            Shape::MultiTenant => {
                config.jwt_secret = Some(JWT_SECRET.to_string());
            }
            Shape::Hosted => {
                config.jwt_secret = Some(JWT_SECRET.to_string());
                config.platform = PlatformConfig {
                    enabled: true,
                    local_identity_fixtures_enabled: true,
                    byo_executor_enabled: true,
                    ..PlatformConfig::default()
                };
            }
        }
        if let Some(workspace) = &workspace {
            config.manager_agent = Some(Ok(manager_choice()));
            config.manager_spawn = Some(ManagerSpawnConfig {
                seed: context_of(workspace),
                workdir: workdir.path().join("manager"),
                feed_state: workdir.path().join("manager-feed"),
            });
            config.manager_executor = spec.manager_executor.clone();
        }
        if spec.recordings {
            config.recordings_dir = Some(workdir.path().join("recordings"));
        }
        let feed_state = workdir.path().join("manager-feed");
        let controller = Arc::new(TestTaskController::new());
        let server_config = config.clone();
        let harness = match spec.database {
            database if spec.resolved_roles => {
                RestHarness::start_with_resolved_roles(controller, config, database).await
            }
            Some(database) => {
                RestHarness::start_with_config_and_database(controller, config, database).await
            }
            None => RestHarness::start_with_config(controller, config).await,
        };
        for (index, (org, executor)) in spec.executors.iter().enumerate() {
            enroll_executor(&harness.db, org, executor, index).await;
        }
        Self {
            base: harness.rest_url.clone(),
            harness: Some(harness),
            server_config: Some(server_config),
            auth: match spec.shape {
                Shape::SingleUser if spec.single_user_jwt => Auth::Jwt,
                Shape::SingleUser => Auth::None,
                Shape::MultiTenant | Shape::Hosted => Auth::Jwt,
            },
            client: reqwest::Client::new(),
            feed_state: spec.manager.then_some(feed_state),
            _keep: vec![Box::new(workspace), Box::new(workdir)],
        }
    }

    /// A hub served elsewhere (the production hosted server).
    pub fn served_at(base: String, auth: Auth, keep: Vec<Box<dyn std::any::Any + Send>>) -> Self {
        Self {
            harness: None,
            base,
            auth,
            client: reqwest::Client::new(),
            server_config: None,
            feed_state: None,
            _keep: keep,
        }
    }

    /// Keep `thing` alive as long as the hub, dropped before everything the
    /// hub already keeps (a server before the fixture it serves).
    pub fn keep(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self._keep.insert(0, thing);
    }

    /// The server's origin (no `/api/v1`), as a session's CLI names it in
    /// `AH_API_BASE_URL`.
    pub fn origin(&self) -> &str {
        &self.base
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base)
    }

    fn db(&self) -> &Database {
        self.harness.as_ref().expect("an in-process hub").db.as_ref()
    }

    /// A request as `org`: with its bearer on a multi-tenant hub, bare on a
    /// single-user one.
    pub fn as_tenant(
        &self,
        request: reqwest::RequestBuilder,
        org: &str,
    ) -> reqwest::RequestBuilder {
        match &self.auth {
            Auth::None => request,
            Auth::Jwt => request.bearer_auth(bearer(org)),
            Auth::Hosted(tenants) => {
                let (token, team) =
                    tenants.get(org).unwrap_or_else(|| panic!("unknown tenant {org}"));
                request
                    .header(reqwest::header::AUTHORIZATION, token)
                    .header("X-AH-Tenant", org)
                    .header("X-AH-Team", team)
                    .header("host", "agent-harbor.com")
            }
        }
    }

    pub async fn get(&self, org: &str, path: &str) -> (u16, serde_json::Value) {
        let response = self
            .as_tenant(self.client.get(self.url(path)), org)
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET {path}: {error}"));
        let status = response.status().as_u16();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    pub async fn post(
        &self,
        org: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let response = self
            .as_tenant(self.client.post(self.url(path)), org)
            .json(body)
            .send()
            .await
            .unwrap_or_else(|error| panic!("POST {path}: {error}"));
        let status = response.status().as_u16();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    /// `GET /api/v1/manager/status` as `org`.
    pub async fn manager_status(&self, org: &str) -> serde_json::Value {
        let (status, body) = self.get(org, "/manager/status").await;
        assert_eq!(status, 200, "manager status of {org}: {body}");
        body
    }

    /// Why the Manager is not running for `org`, or "running".
    pub async fn manager_state(&self, org: &str) -> String {
        let status = self.manager_status(org).await;
        if status["evaluation"]["running"] == true {
            "running".to_string()
        } else {
            format!(
                "not running: {} ({})",
                status["evaluation"]["reason"]["message"], status["evaluation"]["reason"]["code"]
            )
        }
    }

    /// Start a conversation as `org`; its id.
    pub async fn start_conversation(&self, org: &str, message: &str) -> String {
        let (status, body) = self
            .post(
                org,
                "/manager/conversations",
                &serde_json::json!({ "message": message }),
            )
            .await;
        assert_eq!(status, 201, "start a conversation as {org}: {body}");
        body["id"]
            .as_str()
            .unwrap_or_else(|| panic!("a conversation id: {body}"))
            .to_string()
    }

    /// The Manager sessions `org` sees (`GET /api/v1/sessions`, filtered to
    /// the Manager's role label), as JSON, waiting up to `within` for
    /// `count` of them.
    pub async fn manager_sessions_within(
        &self,
        org: &str,
        count: usize,
        within: Duration,
    ) -> Vec<serde_json::Value> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let (_, body) = self.get(org, "/sessions").await;
            let sessions: Vec<serde_json::Value> = body["items"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|session| session["task"]["labels"][MANAGER_ROLE_LABEL].is_string())
                .collect();
            if sessions.len() >= count || tokio::time::Instant::now() >= until {
                return sessions;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The executor `session` of `org` was placed on, when it was placed.
    pub async fn placed_on(&self, org: &str, session: &str) -> Option<String> {
        let tenant = TenantContext::new(TenantId::new(org).expect("a tenant id"));
        HostedExecutorAssignmentStore::for_database(self.db(), &tenant)
            .get(session)
            .await
            .expect("read the session's placement")
            .map(|assignment| assignment.executor_id)
    }

    /// The executor an ordinary task of `org` with no `--executor` is placed
    /// on: the answer of the standard selection, which a Manager with no
    /// `manager.executor` must get too. `None` when the task ran on the hub.
    pub async fn standard_selection(&self, org: &str) -> Option<String> {
        let choice = manager_choice();
        let (status, body) = self
            .post(
                org,
                "/tasks",
                &serde_json::json!({
                    "prompt": "an ordinary task, to see where the standard selection places it",
                    "repo": { "mode": "none" },
                    "runtime": { "type": "local" },
                    "output": { "format": "text", "flavor": "native" },
                    "agents": [{
                        "agent": { "software": choice.agent },
                        "model": choice.model.clone().unwrap_or_default(),
                    }],
                }),
            )
            .await;
        assert!(
            (200..300).contains(&status),
            "an ordinary task of {org} was refused ({status}): {body}"
        );
        let session = body["session_ids"][0]
            .as_str()
            .unwrap_or_else(|| panic!("the ordinary task's session: {body}"))
            .to_string();
        self.placed_on(org, &session).await
    }
}

/// An executor's advertised feature.
fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// Leave `executor` connected to `org` the way the gateway does: a live
/// issuance, a live gateway lease bound to its serial and the inventory its
/// `Hello` persisted.
pub async fn enroll_executor(db: &Database, org: &str, executor: &str, index: usize) {
    let now = chrono::Utc::now().timestamp();
    let gateway = format!("gateway-{executor}");
    let serial = format!("c0ffee{index:04x}{}", uuid::Uuid::new_v4().simple());
    let pool = db.pool();
    ServerNodeStore::new(pool)
        .register(&gateway, "manager-hub", &format!("internal-{gateway}"))
        .await
        .expect("register the gateway node");
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: executor.to_string(),
            spiffe_id: format!("spiffe://executors.agentharbor.test/ah/executor/{executor}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's issued SVID");
    let claim = ExecutorGatewayStore::new(pool)
        .claim_authorized(DEFAULT_CELL_ID, executor, org, &gateway, 3_600, &serial)
        .await
        .expect("claim the executor's gateway lease");
    assert!(claim.claimed, "a fresh gateway claim must win");
    ExecutorFeaturesStore::new(pool)
        .replace_features_for_org(
            executor,
            org,
            &[
                feature("os.linux"),
                feature(ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE),
            ],
        )
        .await
        .expect("record the executor's inventory");
}

/// The single-user hub's one organization.
pub fn default_org() -> &'static str {
    DEFAULT_TENANT_ID
}

/// Collects what is wrong, so one run of a scenario test reports every
/// scenario that fails rather than the first.
#[derive(Default)]
pub struct Findings(Vec<String>);

impl Findings {
    pub fn check(&mut self, ok: bool, what: impl FnOnce() -> String) {
        if !ok {
            self.0.push(what());
        }
    }

    pub fn note(&mut self, what: String) {
        self.0.push(what);
    }

    pub fn finish(self) {
        assert!(
            self.0.is_empty(),
            "{} finding(s):\n- {}",
            self.0.len(),
            self.0.join("\n- ")
        );
    }
}

/// Run a scenario whose future is too large for a test thread's stack (several
/// server boots in one body) on a thread with room for it, with its own
/// multi-threaded runtime and an overall deadline, re-raising its panic.
pub fn run_large<F, Fut>(name: &'static str, scenario: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let outcome = std::thread::Builder::new()
        .name(name.to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build the scenario runtime")
                .block_on(async move {
                    tokio::time::timeout(Duration::from_secs(240), scenario())
                        .await
                        .unwrap_or_else(|_| panic!("{name} did not finish within 240s"))
                })
        })
        .expect("spawn the scenario thread")
        .join();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
