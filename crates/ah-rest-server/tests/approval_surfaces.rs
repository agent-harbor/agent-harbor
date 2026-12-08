// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prepared surface of an approval request (APR-AREQ3 and APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`; milestone AQ4 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! These drive the real handlers over the real `LoginRequestStore`, the real
//! `DatabaseSessionStore`, the real capability grants of AQ2, the real vault
//! (`VaultPaymentMethods` over a temporary vault, unlocked by passphrase) and a
//! real headless Chromium, which they reach through the real DevTools driver
//! and the guard. The page is a synthetic checkout served from loopback
//! (`ah_approval_surface::testkit`), reached by `*.localhost` names; no real
//! site is contacted. Only the live-delivery backend (`TaskController`) is a
//! recording double, so the tests can see what a parked session was told, and
//! the grantee resolver is the test-support stub, as in `approval_requests.rs`.
//! Card numbers are public test numbers; the payee and the site are invented.
//!
//! What is not real: the surface's *display host*. In production the daemon
//! creates the browser's debugging pipe, `ah desktop login-session
//! --approval-surface --cdp-pipe` starts the Chromium on it in a nested
//! compositor behind noVNC, and the daemon registers its end of the pipe
//! (`state.approval_surface_hosts`). These tests start a headless Chromium on
//! a pipe the same way (`ah_approval_surface::SurfaceBrowser`, the same
//! command line) and register its connection themselves. The launcher's
//! arguments are unit-tested in `ah-cli` (`login_session_cmd`) and
//! `handlers::login`; the compositor and noVNC were not run here.
//!
//! The person's decisions and handles carry the person credential of
//! APR-AREQ6: the person's UI token, confirmed by a stand-in for the operating
//! system's prompt (`common/person_presence.rs`), which confirms every prompt;
//! `approval_person_credential.rs` covers the refusals.
//!
//! A missing Chromium fails the tests with the instruction to set
//! `AH_TEST_CHROMIUM`: a skip would read as a pass.
//!
//! @tag approval-surfaces
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

#![allow(dead_code, clippy::disallowed_methods)]

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use ah_approval_surface::testkit::{
    Browser, FixtureShop, OTHER_HOST, SHOP_HOST, START_PAGE_WAIT, wait_for_start_page,
};
use ah_approval_surface::{CdpPageDriver, PageDriver, PaymentDetails, PaymentMethod};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{LoginRequestFilter, LoginRequestStore, TenantContext};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalCompletion, ApprovalDecisionRequest, ApprovalDetail,
    ApprovalEvidence, ApprovalRequest, ApprovalStep, ApprovalStepKind, ApprovalSurface,
    ApprovalVerdict, Capability, CapabilityLimits, CapabilityPolicyBody, CeilingEntry,
    CreateApprovalRequest, CreateCapabilityGrants, CreateTaskRequest, GrantSpec, LoginStatus,
    LoginSurfaceViewerQuery, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus, SurfaceAction, SurfaceActionResult, WithdrawApprovalRequest,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approval_surfaces::{
    get_approval_surface, post_surface_action, verify_surface_completion,
};
use ah_rest_server::handlers::approvals::{
    create_approval_request, decide_approval_request, get_approval_request,
    withdraw_approval_request,
};
use ah_rest_server::handlers::capability_policy::put_capability_policy;
use ah_rest_server::handlers::session_capabilities::create_capability_grants;
use ah_rest_server::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use ah_rest_server::models::SessionStore;
use ah_rest_server::payment_methods::{PaymentMethods, VaultPaymentMethods};
use ah_rest_server::sdk_auth::SdkAuthContext;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use zeroize::Zeroizing;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;
#[path = "common/person_presence.rs"]
mod person_presence;

// ---------------------------------------------------------------------------
// Harness (the pieces of `approval_requests.rs` these tests need)

/// Records what a resumed session is handed, per session id.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
    resumed: Mutex<Vec<String>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }

    fn resumed(&self) -> Vec<String> {
        self.resumed.lock().unwrap().clone()
    }
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resumed.lock().unwrap().push(session_id.to_string());
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "initial".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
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
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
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

/// The task an agent's SDK token is scoped to in these tests.
const AGENT_TASK: &str = "task-acq";

struct Harness {
    state: AppState,
    controller: Arc<RecordingController>,
    resolver: Arc<StubGranteeResolver>,
    tenant: TenantContext,
    /// The person's UI credential (the desktop app's token), which with the
    /// stand-in's confirmation is the person credential (APR-AREQ6).
    ui_token: String,
    /// The stand-in for the operating system's confirmation of the person.
    presence: Arc<person_presence::ScriptedPresence>,
}

/// An authority for an authenticated, bound person holding exactly `grants`.
fn person_authority(grants: &[RequestCategory]) -> OrgContextAuthority2 {
    OrgContextAuthority2 {
        workspace_role: WorkspaceRole::Operator,
        authenticated: true,
        bound_identity: true,
        grants: grants.iter().copied().collect::<BTreeSet<_>>(),
        wildcard: false,
        spend_envelope: None,
    }
}

impl Harness {
    async fn new() -> Self {
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };
        // Read-only deps: the tests inject their own `TaskController` and drive
        // the handlers directly.
        let mut state = DefaultServerDependencies::new_read_only(config)
            .await
            .expect("deps")
            .into_state();
        let controller = Arc::new(RecordingController::default());
        state.task_controller = Some(controller.clone());
        let resolver = Arc::new(StubGranteeResolver::with(
            WorkspaceRole::Operator,
            person_authority(&[RequestCategory::PublicationApprove]),
        ));
        state.grantee_resolver = resolver.clone();
        let presence = person_presence::ScriptedPresence::confirming();
        state.person_credentials = presence.credentials();
        let ui_token = state
            .ui_auth
            .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
            .expect("mint the person's UI token");
        Self {
            state,
            controller,
            resolver,
            tenant: TenantContext::default(),
            ui_token,
            presence,
        }
    }

    /// The headers of `caller`'s request: a person's carry the person's UI
    /// credential; an agent has none.
    fn headers(&self, caller: &Caller) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        if matches!(caller, Caller::Person(_)) {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("AhUiToken {}", self.ui_token).parse().expect("header"),
            );
        }
        headers
    }

    /// Set the grants the next person caller resolves to.
    fn person_holds(&self, grants: &[RequestCategory]) {
        self.resolver.set_authority(person_authority(grants));
    }

    /// A task-backed session parked on a request: `Paused`, as
    /// `Session::await_approval` leaves it.
    async fn parked_session(&self) -> String {
        let session_id = self.session().await;
        self.set_status(&session_id, SessionStatus::Paused).await;
        session_id
    }

    /// A session persisted under [`AGENT_TASK`], the way a launched task's
    /// session is: the agent's SDK token owns it, and a request an agent
    /// raises for a session of another task is refused.
    async fn session(&self) -> String {
        let store = &self.state.session_store;
        // The task row exists once; creating it again is a harmless refusal,
        // and a real failure shows when the session is inserted below.
        let _ = ah_local_db::TaskStore::new(self.state.db.pool(), &self.tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(AGENT_TASK.to_string())),
                prompt: "acquire servers".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await;
        let seed = store.create_session(&make_task_request()).await.expect("create session");
        let mut internal =
            store.get_session(&seed[0]).await.unwrap().expect("the seed session exists");
        internal.session.id = format!("ses-{}", uuid::Uuid::new_v4().simple());
        let session_id = internal.session.id.clone();
        store
            .insert_session(internal, Some(AGENT_TASK.to_string()), None)
            .await
            .expect("insert the task's session");
        session_id
    }

    async fn set_status(&self, session_id: &str, status: SessionStatus) {
        let store: &Arc<dyn SessionStore> = &self.state.session_store;
        let mut internal = store.get_session(session_id).await.unwrap().expect("session exists");
        internal.session.status = status;
        store.update_session(session_id, &internal).await.unwrap();
    }

    async fn status_of(&self, session_id: &str) -> SessionStatus {
        self.state
            .session_store
            .get_session(session_id)
            .await
            .unwrap()
            .unwrap()
            .session
            .status
    }

    /// An agent's call: an SDK token scoped to [`AGENT_TASK`].
    async fn agent_raises(
        &self,
        body: CreateApprovalRequest,
    ) -> Result<ApprovalRequest, ServerError> {
        create_approval_request(
            Extension(self.tenant.clone()),
            Extension(RequestPrincipal::default()),
            Extension(AuthenticatedTenantPrincipal::default()),
            Some(Extension(agent_context(AGENT_TASK))),
            State(self.state.clone()),
            Json(body),
        )
        .await
        .map(|json| json.0)
    }

    async fn decide(
        &self,
        caller: &Caller,
        id: &str,
        body: ApprovalDecisionRequest,
    ) -> Result<ApprovalRequest, ServerError> {
        decide_approval_request(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            self.headers(caller),
            Json(body),
        )
        .await
        .map(|json| json.0)
    }

    async fn get(&self, caller: &Caller, id: &str) -> Result<ApprovalRequest, ServerError> {
        get_approval_request(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
        )
        .await
        .map(|json| json.0)
    }

    async fn withdraw(&self, caller: &Caller, id: &str) -> Result<ApprovalRequest, ServerError> {
        withdraw_approval_request(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            Some(Json(WithdrawApprovalRequest {
                reason: Some("no longer needed".into()),
            })),
        )
        .await
        .map(|json| json.0)
    }
}

/// Who calls: a person (a JWT principal) or an agent (an SDK token).
enum Caller {
    Person(&'static str),
    PersonWithAgentRole(&'static str),
    Agent(&'static str),
}

impl Caller {
    fn principal(&self) -> RequestPrincipal {
        match self {
            Caller::Person(sub) => RequestPrincipal(Some(claims(sub, &[]))),
            Caller::PersonWithAgentRole(sub) => RequestPrincipal(Some(claims(sub, &["agent"]))),
            Caller::Agent(_) => RequestPrincipal::default(),
        }
    }

    fn sdk(&self) -> Option<Extension<SdkAuthContext>> {
        match self {
            Caller::Agent(task) => Some(Extension(agent_context(task))),
            _ => None,
        }
    }
}

fn claims(sub: &str, roles: &[&str]) -> Claims {
    Claims {
        sub: sub.to_string(),
        exp: usize::MAX,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: roles.iter().map(|r| r.to_string()).collect(),
        active_team_id: None,
    }
}

fn agent_context(task: &str) -> SdkAuthContext {
    SdkAuthContext {
        task_id: task.to_string(),
        org_id: None,
        active_team_id: None,
        subject: "acq-agent".to_string(),
        role: "worker".to_string(),
        origin: None,
        session_id: None,
    }
}

/// An ISO 8601 instant `hours` from now.
fn in_hours(hours: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(hours))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn request_for(step: ApprovalStep, session_id: Option<String>) -> CreateApprovalRequest {
    CreateApprovalRequest {
        category: "publication.approve".to_string(),
        step,
        evidence: vec![ApprovalEvidence {
            kind: "capture".into(),
            label: "Listing page".into(),
            reference: Some("captures/listing-1.png".into()),
            excerpt: Some("Server, 64 cores, listed for sale".into()),
        }],
        task_id: None,
        session_id,
        surface: None,
        expires_at: in_hours(24),
    }
}

const C: &str = "seller-c@example.test";

/// The grants of an operator who may change policy and grant every capability.
fn operator_grants() -> [RequestCategory; 3] {
    [
        RequestCategory::OrgChange,
        RequestCategory::PublicationApprove,
        RequestCategory::SpendApprove,
    ]
}

fn limits() -> CapabilityLimits {
    CapabilityLimits::default()
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn spec(capability: Capability, limits: CapabilityLimits, window: Option<u64>) -> GrantSpec {
    GrantSpec {
        capability,
        limits,
        cancel_window_seconds: window,
        expires_at: None,
        duration_seconds: Some(3600),
        deny: false,
    }
}

fn ceiling(capability: Capability, limits: CapabilityLimits) -> CeilingEntry {
    CeilingEntry {
        capability,
        limits,
        min_cancel_window_seconds: None,
        max_duration_seconds: None,
    }
}

fn payment_step(payee: &str, amount_minor: Option<u64>, currency: &str) -> ApprovalStep {
    ApprovalStep {
        kind: ApprovalStepKind::Payment,
        summary: format!("Pay {payee}"),
        counterparty: Some(payee.to_string()),
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: vec![ApprovalDetail {
            label: "reference".into(),
            value: "INV-7".into(),
        }],
        site: None,
        amount_minor,
        currency: Some(currency.to_string()),
    }
}

fn spend_request(step: ApprovalStep, session_id: &str) -> CreateApprovalRequest {
    let mut request = request_for(step, Some(session_id.to_string()));
    request.category = "spend.approve".to_string();
    request
}

fn approve(edited: Option<&str>) -> ApprovalDecisionRequest {
    ApprovalDecisionRequest {
        decision: ApprovalVerdict::Approve,
        edited_text: edited.map(str::to_string),
        reason: None,
    }
}

// ---------------------------------------------------------------------------
// The surface harness

const CARD: &str = "4242424242424242";
const CARD_SPACED: &str = "4242 4242 4242 4242";
const IBAN: &str = "DE89370400440532013000";
const HOLDER: &str = "Pat Example";
const PAYEE: &str = "Example Hosting";
const METHOD: &str = "virtual-card-1";
const PASSPHRASE: &str = "payment-test-passphrase";

/// Sets an environment variable and restores it on drop (the tests are
/// `serial(env)`).
struct EnvGuard(&'static str, Option<std::ffi::OsString>);

impl EnvGuard {
    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(name);
        // SAFETY of the call: `set_var` is not thread-safe against concurrent
        // environment reads; these tests are `serial(env)`.
        unsafe { std::env::set_var(name, value) };
        Self(name, previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.1.take() {
            Some(value) => unsafe { std::env::set_var(self.0, value) },
            None => unsafe { std::env::remove_var(self.0) },
        }
    }
}

/// A process-wide capture of everything the server traces, at every level and
/// on every thread, so a test can require that a secret is in none of it.
fn captured_logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
            type Writer = Sink;
            fn make_writer(&'a self) -> Sink {
                self.clone()
            }
        }
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(Sink(Arc::clone(&buffer)))
            .finish();
        // Another subscriber may already be installed by an earlier test of
        // this process; then the capture is simply empty.
        let _ = tracing::subscriber::set_global_default(subscriber);
        buffer
    })
}

struct World {
    harness: Harness,
    shop: FixtureShop,
    browser: Browser,
    /// A second connection to the page: the person at the surface, and the
    /// test's view of what the page's fields hold.
    peek: CdpPageDriver,
    /// Everything the agent's credential was ever answered with.
    transcript: Mutex<Vec<String>>,
    _registry: tempfile::TempDir,
    _env: EnvGuard,
    _vault: Option<tempfile::TempDir>,
}

impl World {
    async fn new() -> Self {
        let _ = captured_logs();
        let registry = tempfile::tempdir().expect("registry directory");
        let env = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path());
        let harness = Harness::new().await;
        let shop = FixtureShop::start();
        let browser =
            Browser::launch(&shop.url("/checkout"), &[]).unwrap_or_else(|e| panic!("{e}"));
        // The person's view of the page and the test's: a session of its own
        // over the browser's pipe.
        let mut peek = browser.driver().await.expect("attach to Chromium");
        wait_for_start_page(&mut peek, SHOP_HOST, &shop, START_PAGE_WAIT)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        Self {
            harness,
            shop,
            browser,
            peek,
            transcript: Mutex::new(Vec::new()),
            _registry: registry,
            _env: env,
            _vault: None,
        }
    }

    /// Install a real vault holding the test card as the payment method store.
    fn with_vault(&mut self, method: &PaymentMethod) {
        let dir = tempfile::tempdir().expect("vault directory");
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create(PASSPHRASE).expect("create the vault");
        let methods = VaultPaymentMethods::new(dir.path().to_path_buf(), Some(PASSPHRASE.into()));
        methods.store(method).expect("store the payment method");
        self.harness.state.config.payment_methods = Some(Arc::new(methods));
        self._vault = Some(dir);
    }

    /// Hand the server the browser of request `id`'s surface over its pipe, as
    /// the daemon does when it provisions one.
    fn host_surface(&self, id: &str) {
        self.harness
            .state
            .approval_surface_hosts
            .register(id, self.browser.surface().connection());
    }

    fn surface(
        &self,
        path: &str,
        completion: ApprovalCompletion,
        method: Option<&str>,
    ) -> ApprovalSurface {
        ApprovalSurface {
            url: self.shop.url(path),
            completion,
            payment_method: method.map(str::to_string),
        }
    }

    /// What the agent's credential was answered with, as one string.
    fn agent_saw(&self) -> String {
        self.transcript.lock().unwrap().join("\n")
    }

    fn remember(&self, text: String) {
        self.transcript.lock().unwrap().push(text);
    }

    /// The agent raises a request carrying a surface.
    async fn agent_raises_with(
        &self,
        step: ApprovalStep,
        session: &str,
        surface: Option<ApprovalSurface>,
    ) -> Result<ApprovalRequest, ServerError> {
        let mut body = spend_request(step, session);
        body.surface = surface;
        let outcome = self.harness.agent_raises(body).await;
        self.remember(match &outcome {
            Ok(request) => serde_json::to_string(request).unwrap(),
            Err(error) => error.to_string(),
        });
        if let Ok(request) = &outcome {
            if request.surface.is_some() {
                self.host_surface(&request.id);
            }
        }
        outcome
    }

    /// The agent reads its request.
    async fn agent_reads(&self, id: &str) -> ApprovalRequest {
        let request = self.harness.get(&Caller::Agent(AGENT_TASK), id).await.expect("read");
        self.remember(serde_json::to_string(&request).unwrap());
        request
    }

    /// An action on a request's surface, by `caller`; an agent's answers are
    /// kept in the transcript.
    async fn act(
        &self,
        caller: &Caller,
        id: &str,
        action: SurfaceAction,
    ) -> Result<SurfaceActionResult, ServerError> {
        let outcome = post_surface_action(
            Extension(self.harness.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.harness.state.clone()),
            Path(id.to_string()),
            Json(action),
        )
        .await
        .map(|json| json.0);
        if matches!(caller, Caller::Agent(_)) {
            self.remember(match &outcome {
                Ok(result) => serde_json::to_string(result).unwrap(),
                Err(error) => error.to_string(),
            });
        }
        outcome
    }

    async fn agent_acts(
        &self,
        id: &str,
        action: SurfaceAction,
    ) -> Result<SurfaceActionResult, ServerError> {
        self.act(&Caller::Agent(AGENT_TASK), id, action).await
    }

    async fn type_text(
        &self,
        id: &str,
        selector: &str,
        text: &str,
    ) -> Result<SurfaceActionResult, ServerError> {
        self.agent_acts(
            id,
            SurfaceAction::Type {
                selector: selector.into(),
                text: text.into(),
            },
        )
        .await
    }

    /// What the page's control holds.
    async fn value(&mut self, selector: &str) -> String {
        self.peek
            .peek_value(selector)
            .await
            .unwrap_or_else(|e| panic!("{selector}: {e}"))
    }

    /// The audit trail of a request, read through the agent's credential.
    async fn audit_of(&self, id: &str) -> Vec<ah_rest_api_contract::ApprovalAuditEntry> {
        self.harness.get(&Caller::Agent(AGENT_TASK), id).await.expect("read").audit
    }
}

fn payment(site: &str, payee: &str, amount_minor: u64) -> ApprovalStep {
    let mut step = payment_step(payee, Some(amount_minor), "USD");
    step.site = Some(site.to_string());
    step
}

fn card() -> PaymentMethod {
    PaymentMethod {
        id: METHOD.into(),
        label: "virtual card".into(),
        currency: Some("USD".into()),
        details: PaymentDetails::Card {
            number: Zeroizing::new(CARD.into()),
            exp_month: 6,
            exp_year: 2031,
            security_code: Some(Zeroizing::new("737".into())),
            holder: Some(Zeroizing::new(HOLDER.into())),
        },
    }
}

impl Harness {
    async fn put_policy_as_operator(&self, scope: &str, body: CapabilityPolicyBody) {
        self.person_holds(&operator_grants());
        let _ = put_capability_policy(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Path(scope.to_string()),
            axum::extract::Query(Default::default()),
            self.headers(&Caller::Person("operator")),
            Json(ah_rest_api_contract::CapabilityPolicyUpdate::from(body)),
        )
        .await
        .expect("set the policy");
    }

    /// The operator grants `session` the payment capability, within caps and
    /// payees, with no cancel window.
    async fn grant_payment(
        &self,
        session: &str,
        max_per_step_minor: u64,
        payees: &[&str],
        sites: &[&str],
    ) {
        self.put_policy_as_operator(
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![ceiling(Capability::Pay, limits())],
                ..Default::default()
            },
        )
        .await;
        let _ = create_capability_grants(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            self.headers(&Caller::Person("operator")),
            Json(CreateCapabilityGrants {
                session_id: session.to_string(),
                profile: None,
                grants: vec![spec(
                    Capability::Pay,
                    CapabilityLimits {
                        max_per_step_minor: Some(max_per_step_minor),
                        currency: Some("USD".into()),
                        counterparties: names(payees),
                        sites: names(sites),
                        ..limits()
                    },
                    Some(0),
                )],
            }),
        )
        .await
        .expect("grant the payment capability");
    }
}

fn selector_values(result: &SurfaceActionResult) -> Vec<(&str, &str)> {
    result.fields.iter().map(|f| (f.selector.as_str(), f.class.as_str())).collect()
}

fn refused(outcome: &Result<SurfaceActionResult, ServerError>) -> bool {
    matches!(outcome, Err(ServerError::Forbidden(_)))
}

// ---------------------------------------------------------------------------
// APR-AREQ3: without the capability, Agent Harbor never types into payment,
// identity or address fields

/// A scripted attempt to fill a card-number, IBAN or address field on the
/// fixture checkout is refused and audited; navigation and the other fields
/// work.
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn approval_surface_refuses_typing_into_payment_fields() {
    let mut log = FailureLog::new("approval-surfaces", "refuses-typing-into-payment-fields");
    let mut world = World::new().await;
    let session = world.harness.parked_session().await;
    let request = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface("/checkout", ApprovalCompletion::PersonConfirms, None)),
        )
        .await
        .expect("raise the request");
    assert_eq!(
        request.status,
        LoginStatus::Pending,
        "no grant: a person decides"
    );
    assert!(request.surface.is_some(), "the request carries its surface");
    let id = request.id.clone();

    // The page's fields, classified; never a value.
    let listing = world.agent_acts(&id, SurfaceAction::Fields).await.expect("list the fields");
    log.record(format_args!("fields: {:?}", selector_values(&listing)));
    let class_of = |selector: &str| {
        listing
            .fields
            .iter()
            .find(|f| f.selector == selector)
            .map(|f| f.class.clone())
            .unwrap_or_default()
    };
    assert_eq!(class_of("#cc"), "payment");
    assert_eq!(class_of("#iban"), "payment");
    assert_eq!(class_of("#street"), "address");
    assert_eq!(class_of("#given"), "identity");
    assert_eq!(class_of("#coupon"), "other");

    // Card number, IBAN and address are refused; nothing reaches the page.
    let attempts = [
        ("#cc", CARD, "payment"),
        ("#iban", IBAN, "payment"),
        ("#street", "1 Example Street", "address"),
        ("#postal", "12345", "address"),
        ("#given", "Pat", "identity"),
        ("#cvc", "737", "payment"),
        ("#exp-m", "06", "payment"),
    ];
    for (selector, text, class) in attempts {
        let outcome = world.type_text(&id, selector, text).await;
        log.record(format_args!("type into {selector}: {outcome:?}"));
        assert!(
            refused(&outcome),
            "{selector} must be refused, got {outcome:?}"
        );
        let message = outcome.unwrap_err().to_string();
        assert!(
            message.contains(class),
            "{selector}: the refusal names the class: {message}"
        );
        assert_eq!(
            world.value(selector).await,
            "",
            "{selector} must stay empty"
        );
    }
    // Card and IBAN text is refused in any field, too.
    for text in [CARD, CARD_SPACED, IBAN] {
        let outcome = world.type_text(&id, "#notes", text).await;
        assert!(refused(&outcome), "{text}: {outcome:?}");
        assert_eq!(world.value("#notes").await, "");
    }
    // Submitting the form that holds those fields is the person's.
    assert!(refused(
        &world
            .agent_acts(
                &id,
                SurfaceAction::Click {
                    selector: "#pay-now".into()
                }
            )
            .await
    ));
    assert!(world.shop.posts().is_empty(), "no order went out");

    // Every refusal is audited on the request, and no audit entry carries the
    // text that was refused.
    let audit = world.audit_of(&id).await;
    let refusals: Vec<_> = audit
        .iter()
        .filter(|e| e.event == ApprovalAuditEvent::Refused)
        .map(|e| e.detail.clone().unwrap_or_default())
        .collect();
    log.record(format_args!("refusals: {refusals:#?}"));
    assert_eq!(refusals.len(), attempts.len() + 3 + 1, "{refusals:#?}");
    for (selector, _, class) in attempts {
        assert!(
            refusals
                .iter()
                .any(|d| d.contains(&format!("'{selector}'")) && d.contains(class)),
            "{selector} refusal audited: {refusals:#?}"
        );
    }
    let audit_text = serde_json::to_string(&audit).unwrap();
    for refused_text in [CARD, CARD_SPACED, IBAN, "1 Example Street"] {
        assert!(
            !audit_text.contains(refused_text),
            "the audit carries refused text {refused_text}"
        );
    }
    assert!(
        audit
            .iter()
            .filter(|e| e.event == ApprovalAuditEvent::Refused)
            .all(|e| { e.actor_kind == ah_rest_api_contract::ApprovalActorKind::Agent }),
        "the actor of a refusal is recorded"
    );

    // Navigation and the other fields work.
    for (selector, text) in [
        ("#coupon", "SPRING"),
        ("#notes", "Ship on a pallet"),
        ("#email", "buyer@example.test"),
        ("#q", "rack server"),
    ] {
        world
            .type_text(&id, selector, text)
            .await
            .unwrap_or_else(|e| panic!("{selector}: {e}"));
        assert_eq!(world.value(selector).await, text);
    }
    world
        .agent_acts(
            &id,
            SurfaceAction::Click {
                selector: "#terms".into(),
            },
        )
        .await
        .expect("a checkbox");
    let moved = world
        .agent_acts(
            &id,
            SurfaceAction::Click {
                selector: "#to-catalog".into(),
            },
        )
        .await
        .expect("a link");
    assert!(moved.url.ends_with("/catalog"), "{}", moved.url);
    let back = world
        .agent_acts(
            &id,
            SurfaceAction::Navigate {
                url: world.shop.url("/checkout"),
            },
        )
        .await
        .expect("navigate");
    assert!(back.url.ends_with("/checkout"));
    for bad in ["javascript:alert(1)", "file:///etc/passwd"] {
        let outcome = world.agent_acts(&id, SurfaceAction::Navigate { url: bad.into() }).await;
        assert!(
            matches!(outcome, Err(ServerError::BadRequest(_))),
            "{bad}: {outcome:?}"
        );
    }

    // A person answering the request is the confirmation: it ends the surface.
    world.harness.person_holds(&[RequestCategory::SpendApprove]);
    let decided = world
        .harness
        .decide(&Caller::Person("person-1"), &id, approve(None))
        .await
        .expect("confirm");
    assert_eq!(decided.status, LoginStatus::Completed);
    let after = world.agent_acts(&id, SurfaceAction::Fields).await;
    assert!(matches!(after, Err(ServerError::Conflict(_))), "{after:?}");
    let told = world.harness.controller.injected_for(&session);
    assert!(
        told.iter()
            .any(|m| m.contains("confirmed by a person") && m.contains("Do not repeat")),
        "{told:?}"
    );
}

// ---------------------------------------------------------------------------
// APR-AREQ3: completion by the person's confirmation or a verifiable one; the
// handle and the heartbeat are a person's; a surface needs a page

#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn approval_surface_completion_is_confirmed_or_verified_and_its_handle_is_a_persons() {
    let mut world = World::new().await;
    let session = world.harness.parked_session().await;

    // --- verifiable completion -------------------------------------------------
    let confirmation = world.shop.url("/confirmed");
    let request = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PageUrlStartsWith {
                    url: confirmation.clone(),
                },
                None,
            )),
        )
        .await
        .expect("raise");
    let id = request.id.clone();
    // Not there yet: the request stays pending.
    let early = verify(&world, &Caller::Agent(AGENT_TASK), &id).await;
    assert!(matches!(early, Err(ServerError::Conflict(_))), "{early:?}");
    // The agent cannot open the confirmation page itself, and the attempt is audited.
    let forged = world
        .agent_acts(
            &id,
            SurfaceAction::Navigate {
                url: confirmation.clone(),
            },
        )
        .await;
    assert!(refused(&forged), "{forged:?}");
    assert!(
        world.audit_of(&id).await.iter().any(|e| e.event == ApprovalAuditEvent::Refused
            && e.detail.as_deref().unwrap_or_default().contains("navigate")),
        "the attempt is audited"
    );
    assert!(matches!(
        verify(&world, &Caller::Agent(AGENT_TASK), &id).await,
        Err(ServerError::Conflict(_))
    ));
    // The person completes the step in the surface's window; Agent Harbor reads
    // the page's address itself and completes the request.
    world
        .peek
        .navigate(&confirmation)
        .await
        .expect("the person reaches the confirmation page");
    let done = verify(&world, &Caller::Agent(AGENT_TASK), &id).await.expect("verified");
    assert_eq!(done.status, LoginStatus::Completed);
    let decision = done.decision.expect("a decision");
    assert_eq!(decision.decided_by, "surface-verification");
    assert!(
        done.audit.iter().any(|e| e.event == ApprovalAuditEvent::Approved
            && e.detail.as_deref().unwrap_or_default().contains("verified"))
    );
    let told = world.harness.controller.injected_for(&session);
    assert!(
        told.iter().any(|m| m.contains("verified the confirmation page")),
        "{told:?}"
    );
    assert!(
        matches!(
            verify(&world, &Caller::Agent(AGENT_TASK), &id).await,
            Err(ServerError::Conflict(_))
        ),
        "a completed request is not verified again"
    );

    // A request completed by a person's confirmation has nothing to verify.
    let session2 = world.harness.parked_session().await;
    world.peek.navigate(&world.shop.url("/checkout")).await.unwrap();
    let confirmed = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session2,
            Some(world.surface("/checkout", ApprovalCompletion::PersonConfirms, None)),
        )
        .await
        .expect("raise");
    assert!(matches!(
        verify(&world, &Caller::Agent(AGENT_TASK), &confirmed.id).await,
        Err(ServerError::BadRequest(_))
    ));

    // --- the handle is a person's -------------------------------------------------
    let handle = |caller: Caller, id: String, viewer: LoginSurfaceViewerQuery| {
        let state = world.harness.state.clone();
        let tenant = world.harness.tenant.clone();
        let headers = world.harness.headers(&caller);
        async move {
            get_approval_surface(
                Extension(tenant),
                Extension(caller.principal()),
                Extension(AuthenticatedTenantPrincipal::default()),
                caller.sdk(),
                State(state),
                Path(id),
                Query(viewer),
                headers,
            )
            .await
            .map(|json| json.0)
        }
    };
    let remote = LoginSurfaceViewerQuery {
        on_ah_host: false,
        has_local_display: false,
    };
    let refused_agent = handle(Caller::Agent(AGENT_TASK), confirmed.id.clone(), remote).await;
    assert!(
        matches!(refused_agent, Err(ServerError::Forbidden(_))),
        "{refused_agent:?}"
    );
    let person = handle(Caller::Person("person-1"), confirmed.id.clone(), remote)
        .await
        .expect("a person's handle");
    assert_eq!(person.kind, "remote_view");
    let path = person.handle.expect("a noVNC handle");
    assert!(
        path.starts_with(&format!("/novnc/{}/", confirmed.id)),
        "{path}"
    );
    let local = handle(
        Caller::Person("person-1"),
        confirmed.id.clone(),
        LoginSurfaceViewerQuery {
            on_ah_host: true,
            has_local_display: true,
        },
    )
    .await
    .expect("a local viewer");
    assert_eq!(local.kind, "local_desktop");
    assert!(local.handle.is_none());
    // The handle's request is scoped to its own id and nothing of the agent's
    // answers carries a handle or a DevTools endpoint.
    let seen = world.agent_saw();
    assert!(!seen.contains("/novnc/"), "the agent never sees a handle");
    assert!(
        !seen.to_ascii_lowercase().contains("devtools"),
        "the agent never sees a DevTools endpoint"
    );

    // --- a surface needs a page the server can reach ------------------------------
    world.harness.state.approval_surface_hosts.remove(&confirmed.id);
    let not_ready = world.agent_acts(&confirmed.id, SurfaceAction::Fields).await;
    assert!(
        matches!(not_ready, Err(ServerError::ServiceUnavailable(_))),
        "{not_ready:?}"
    );

    // A request without a surface has no surface actions.
    let plain = world
        .agent_raises_with(payment(SHOP_HOST, PAYEE, 100), &session2, None)
        .await
        .unwrap();
    let none = world.agent_acts(&plain.id, SurfaceAction::Fields).await;
    assert!(matches!(none, Err(ServerError::NotFound(_))), "{none:?}");

    // --- what a surface may carry ------------------------------------------------
    let bad_surface = |mutate: &dyn Fn(&mut ApprovalSurface, &mut ApprovalStep)| {
        let mut surface = world.surface(
            "/checkout",
            ApprovalCompletion::PersonConfirms,
            Some(METHOD),
        );
        let mut step = payment(SHOP_HOST, PAYEE, 100);
        mutate(&mut surface, &mut step);
        (step, surface)
    };
    let cases: Vec<(&str, (ApprovalStep, ApprovalSurface))> = vec![
        (
            "javascript url",
            bad_surface(&|s, _| s.url = "javascript:alert(1)".into()),
        ),
        (
            "credentials in url",
            bad_surface(&|s, _| s.url = "https://u:p@checkout.example.localhost/".into()),
        ),
        (
            "confirmation url",
            bad_surface(&|s, _| {
                s.completion = ApprovalCompletion::PageUrlStartsWith {
                    url: "file:///x".into(),
                }
            }),
        ),
        (
            "method id",
            bad_surface(&|s, _| s.payment_method = Some("../vault".into())),
        ),
        (
            "method on a message",
            bad_surface(&|_, step| step.kind = ApprovalStepKind::Offer),
        ),
        ("no site", bad_surface(&|_, step| step.site = None)),
        (
            "another site",
            bad_surface(&|_, step| step.site = Some("pay.example.test".into())),
        ),
    ];
    for (what, (step, surface)) in cases {
        let outcome = world.agent_raises_with(step, &session2, Some(surface)).await;
        assert!(
            matches!(outcome, Err(ServerError::BadRequest(_))),
            "{what}: {outcome:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// APR-AREQ6: the surface browser is driven over a pipe, never a debugging port

/// The command line of process `pid`, one argument per item.
#[cfg(unix)]
fn command_line(pid: u32) -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .expect("the browser's command line")
            .split(|b| *b == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Not exercised on the Linux host this was written on.
        let out = std::process::Command::new("ps")
            .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .map(str::to_string)
            .collect()
    }
}

/// `pid` and every process descended from it.
#[cfg(target_os = "linux")]
fn process_tree(pid: u32) -> Vec<u32> {
    let parents: Vec<(u32, u32)> = std::fs::read_dir("/proc")
        .expect("/proc")
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|child| {
            let stat = std::fs::read_to_string(format!("/proc/{child}/stat")).ok()?;
            let ppid = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()?;
            Some((child, ppid))
        })
        .collect();
    let mut tree = vec![pid];
    let mut index = 0;
    while index < tree.len() {
        let parent = tree[index];
        tree.extend(parents.iter().filter(|(_, ppid)| *ppid == parent).map(|(child, _)| *child));
        index += 1;
    }
    tree
}

/// The TCP sockets the processes `pids` hold that are listening (state `0A`
/// in `/proc/net/tcp{,6}`), as `local address` strings. A non-dumpable
/// process's descriptors cannot be listed (the surface browser itself since
/// AQ10, `approval_surface_pipe_not_openable_through_proc`), so only its
/// readable helpers are covered; the browser's own command line and profile
/// are checked for a debugging port instead.
#[cfg(target_os = "linux")]
fn listening_sockets(pids: &[u32]) -> Vec<String> {
    let mut inodes = BTreeSet::new();
    for pid in pids {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                let target = target.to_string_lossy().into_owned();
                if let Some(inode) =
                    target.strip_prefix("socket:[").and_then(|t| t.strip_suffix(']'))
                {
                    inodes.insert(inode.to_string());
                }
            }
        }
    }
    let mut listening = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() > 9 && fields[3] == "0A" && inodes.contains(fields[9]) {
                listening.push(fields[1].to_string());
            }
        }
    }
    listening
}

/// Every file named `DevToolsActivePort` under `dir`.
fn port_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(_)
                    if entry.file_name()
                        == ah_approval_surface::browser::DEVTOOLS_ACTIVE_PORT_FILE =>
                {
                    found.push(path)
                }
                _ => {}
            }
        }
    }
    found
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn approval_surface_browser_has_no_debugging_port() {
    let mut log = FailureLog::new("approval-surfaces", "browser-has-no-debugging-port");
    let mut world = World::new().await;
    let session = world.harness.parked_session().await;
    let request = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface("/checkout", ApprovalCompletion::PersonConfirms, None)),
        )
        .await
        .expect("raise");

    // The server drives the page: a guarded action reaches it over the pipe.
    let fields = world
        .agent_acts(&request.id, SurfaceAction::Fields)
        .await
        .expect("the server drives the surface");
    log.record(format_args!("fields: {}", fields.fields.len()));
    assert!(
        fields.fields.iter().any(|f| f.selector == "#coupon"),
        "{fields:?}"
    );
    assert_eq!(world.value("#coupon").await, "");

    // Its command line has the pipe and no debugging port or address.
    let pid = world.browser.surface().pid().expect("the browser runs");
    let args = command_line(pid);
    log.record(format_args!("browser {pid}: {args:?}"));
    assert!(
        args.iter().any(|a| a == "--remote-debugging-pipe"),
        "the browser is driven over its pipe: {args:?}"
    );
    assert!(
        !args.iter().any(|a| a.starts_with("--remote-debugging-port")
            || a.starts_with("--remote-debugging-address")),
        "no debugging port: {args:?}"
    );

    // No DevToolsActivePort file anywhere in its profile.
    let files = port_files(world.browser.profile());
    assert!(files.is_empty(), "no port file: {files:?}");

    // No process of the browser listens on a TCP port another local process
    // could open.
    #[cfg(target_os = "linux")]
    {
        let tree = process_tree(pid);
        let listening = listening_sockets(&tree);
        log.record(format_args!("tree {tree:?}, listening {listening:?}"));
        assert!(tree.len() > 1, "the browser's helpers were found: {tree:?}");
        assert!(listening.is_empty(), "the browser listens on {listening:?}");
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Not exercised on the Linux host this was written on.
        let out = std::process::Command::new("lsof")
            .args(["-a", "-p", &pid.to_string(), "-iTCP", "-sTCP:LISTEN", "-Fn"])
            .output()
            .expect("lsof");
        let listening = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            !listening.contains('n'),
            "the browser listens on {listening}"
        );
    }
}

/// What another process of the user reaches of `pids` through `/proc`: each
/// `pid fd` whose `/proc/<pid>/fd/<fd>` (0..64) it could open (read-write, as
/// a process writing CDP commands would), and each `pid exe` whose
/// `/proc/<pid>/exe` it could read (only a dumpable process allows either).
/// The probe is a separate `bash`, a child of this test and so a sibling of
/// the browser, not an ancestor of it.
#[cfg(target_os = "linux")]
fn proc_reach(pids: &[u32]) -> Vec<String> {
    let script = r#"
        for pid in "$@"; do
          for n in $(seq 0 63); do
            (exec 9<>"/proc/$pid/fd/$n") 2>/dev/null && echo "$pid fd $n"
          done
          readlink "/proc/$pid/exe" >/dev/null 2>&1 && echo "$pid exe"
        done
        exit 0
    "#;
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(script)
        .arg("proc-probe")
        .args(pids.iter().map(u32::to_string))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the /proc probe");
    String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
}

/// APR-AREQ6 / AQ10: another process of the same user cannot open the surface
/// browser's debugging channel through `/proc/<pid>/fd`, neither the browser's
/// ends nor the server's, while the server's driver still drives the page.
/// Both processes are non-dumpable (the browser by its preload, the server by
/// `debugging_pipe`), so nothing under their `/proc/<pid>` is open to it; the
/// ends are sockets besides, whose `/proc` entries cannot be opened at all.
#[cfg(target_os = "linux")]
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn approval_surface_pipe_not_openable_through_proc() {
    let mut log = FailureLog::new("approval-surfaces", "pipe-not-openable-through-proc");
    let world = World::new().await;
    let session = world.harness.parked_session().await;
    let request = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface("/checkout", ApprovalCompletion::PersonConfirms, None)),
        )
        .await
        .expect("raise");
    let fields = world
        .agent_acts(&request.id, SurfaceAction::Fields)
        .await
        .expect("the server drives the surface");
    log.record(format_args!("fields before: {}", fields.fields.len()));

    let browser = world.browser.surface().pid().expect("the browser runs");
    let server = std::process::id();
    for (what, pid) in [("browser", browser), ("server", server)] {
        let state = ah_approval_surface::nodump::process_is_non_dumpable(pid);
        log.record(format_args!("{what} {pid}: non-dumpable {state:?}"));
        assert_eq!(
            state.ok().flatten(),
            Some(true),
            "the {what} is non-dumpable"
        );
    }
    let reached = proc_reach(&[browser, server]);
    log.record(format_args!(
        "browser {browser}, server {server}: reached {reached:?}"
    ));
    assert!(
        !reached.iter().any(|r| r.starts_with(&format!("{browser} "))),
        "another process of the user reached the browser through /proc: {reached:?}"
    );
    assert!(
        !reached.iter().any(|r| r.starts_with(&format!("{server} "))),
        "another process of the user reached the server through /proc: {reached:?}"
    );

    // The server's driver still drives the page over the same channel.
    let fields = world
        .agent_acts(&request.id, SurfaceAction::Fields)
        .await
        .expect("the server still drives the surface");
    log.record(format_args!("fields after: {}", fields.fields.len()));
    assert!(
        fields.fields.iter().any(|f| f.selector == "#coupon"),
        "{fields:?}"
    );
}

/// APR-AREQ6 on the grants recorded before a deployment stopped meeting it
/// (the polkit action removed, say): a payment grant covers nothing, so the
/// payment is a request the person decides, and a profile that pays is
/// refused when it is granted. Needs no browser: no surface is involved.
#[tokio::test]
async fn an_earlier_payment_grant_covers_nothing_where_aprareq6_is_not_met() {
    let mut log = FailureLog::new("approval-surfaces", "earlier-payment-grant-covers-nothing");
    let harness = Harness::new().await;
    let session = harness.parked_session().await;
    harness.grant_payment(&session, 5_000, &[PAYEE], &[SHOP_HOST]).await;
    let pays = spec(
        Capability::Pay,
        CapabilityLimits {
            max_per_step_minor: Some(5_000),
            currency: Some("USD".into()),
            counterparties: names(&[PAYEE]),
            sites: names(&[SHOP_HOST]),
            ..limits()
        },
        Some(0),
    );
    harness
        .put_policy_as_operator(
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![ceiling(Capability::Pay, limits())],
                profiles: [("procurement".to_string(), vec![pays])].into_iter().collect(),
                ..Default::default()
            },
        )
        .await;

    // The host can no longer confirm the person.
    harness.presence.set_available(false);

    let raised = harness
        .agent_raises(spend_request(payment(SHOP_HOST, PAYEE, 4_200), &session))
        .await
        .expect("raise the payment");
    log.record(format_args!(
        "raised: {:?} covered_by {:?}",
        raised.status, raised.covered_by
    ));
    assert_eq!(raised.status, LoginStatus::Pending, "the person decides it");
    assert!(raised.covered_by.is_none(), "{raised:?}");

    let other = harness.parked_session().await;
    let refused = create_capability_grants(
        Extension(harness.tenant.clone()),
        Extension(Caller::Person("operator").principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        harness.headers(&Caller::Person("operator")),
        Json(CreateCapabilityGrants {
            session_id: other,
            profile: Some("procurement".into()),
            grants: Vec::new(),
        }),
    )
    .await;
    log.record(format_args!("profile grant: {:?}", refused.as_ref().err()));
    match refused {
        Err(ServerError::Forbidden(reason)) => assert!(reason.contains("APR-AREQ6"), "{reason}"),
        other => panic!("the paying profile must be refused: {:?}", other.err()),
    }
}

/// APR-AREQ6 on a payment covered while the deployment met it: if the host
/// can no longer confirm the person before Agent Harbor fills the payment (the
/// polkit action removed, say), the fill is refused with a message naming
/// APR-AREQ6 and audited, and no payment detail reaches the page; the person
/// pays on the surface.
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn a_covered_payment_is_not_filled_once_aprareq6_is_no_longer_met() {
    let mut log = FailureLog::new(
        "approval-surfaces",
        "covered-payment-not-filled-without-aprareq6",
    );
    let mut world = World::new().await;
    world.with_vault(&card());
    let session = world.harness.parked_session().await;
    world.harness.grant_payment(&session, 5_000, &[PAYEE], &[SHOP_HOST]).await;
    let covered = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PersonConfirms,
                Some(METHOD),
            )),
        )
        .await
        .expect("raise the payment");
    log.record(format_args!(
        "covered: {:?} by {:?}",
        covered.status, covered.covered_by
    ));
    assert!(
        covered.covered_by.is_some(),
        "the grant covers it: {covered:?}"
    );

    // The host can no longer confirm the person.
    world.harness.presence.set_available(false);

    let refused = world.agent_acts(&covered.id, SurfaceAction::FillPayment).await;
    log.record(format_args!("fill: {refused:?}"));
    match &refused {
        Err(ServerError::Forbidden(reason)) => {
            assert!(reason.contains("APR-AREQ6"), "{reason}")
        }
        other => panic!("the fill must be refused: {other:?}"),
    }
    for field in ["#cc", "#exp-m", "#exp-y", "#cvc", "#holder"] {
        assert_eq!(world.value(field).await, "", "{field} must stay empty");
    }
    let after = world.agent_reads(&covered.id).await;
    assert!(
        after.audit.iter().any(|entry| entry
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("APR-AREQ6")),
        "the refusal is audited on the request: {:#?}",
        after.audit
    );
}

async fn verify(world: &World, caller: &Caller, id: &str) -> Result<ApprovalRequest, ServerError> {
    let outcome = verify_surface_completion(
        Extension(world.harness.tenant.clone()),
        Extension(caller.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        caller.sdk(),
        State(world.harness.state.clone()),
        Path(id.to_string()),
    )
    .await
    .map(|json| json.0);
    if matches!(caller, Caller::Agent(_)) {
        world.remember(match &outcome {
            Ok(request) => serde_json::to_string(request).unwrap(),
            Err(error) => error.to_string(),
        });
    }
    outcome
}

// ---------------------------------------------------------------------------
// APR-AREQ5: payments use a vault payment method the agent never sees

/// On the fixture checkout a granted session pays with a vault card: the card
/// number appears in the page's fields (and reaches the shop through the page's
/// own form) but is in no response to the agent, no message delivered to its
/// session, no session event, no stored request, grant or audit entry, no log
/// and no recording; a payment over the cap, or to another payee, raises an
/// approval request instead and is never filled.
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn vault_payment_fill_never_reaches_agent_context() {
    let mut log = FailureLog::new(
        "approval-surfaces",
        "vault-fill-never-reaches-agent-context",
    );
    let mut world = World::new().await;
    world.with_vault(&card());
    let session = world.harness.parked_session().await;
    world.harness.grant_payment(&session, 5_000, &[PAYEE], &[SHOP_HOST]).await;

    // Within the grant's cap and payee: covered, so no person decides it.
    let covered = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PersonConfirms,
                Some(METHOD),
            )),
        )
        .await
        .expect("raise the payment");
    log.record(format_args!("covered: {:?}", covered.status));
    assert_eq!(
        covered.status,
        LoginStatus::Completed,
        "the grant covers it"
    );
    assert!(covered.covered_by.is_some());
    let id = covered.id.clone();

    // Agent Harbor fills the payment fields from the vault; the agent gets roles.
    let filled = world.agent_acts_ok(&id, SurfaceAction::FillPayment).await;
    log.record(format_args!("filled: {filled:?}"));
    assert!(
        filled.filled.contains(&"card number".to_string()),
        "{filled:?}"
    );
    assert!(
        filled.left_for_person.iter().any(|c| c == "address"),
        "{filled:?}"
    );
    // The details are in the page's fields ...
    assert_eq!(world.value("#cc").await, CARD);
    assert_eq!(world.value("#exp-m").await, "06");
    assert_eq!(world.value("#exp-y").await, "2031");
    assert_eq!(world.value("#cvc").await, "737");
    assert_eq!(world.value("#holder").await, HOLDER);
    // ... and nothing else was filled: identity, address and the IBAN are the person's.
    for untouched in [
        "#given", "#street", "#postal", "#country", "#iban", "#coupon",
    ] {
        assert_eq!(world.value(untouched).await, "", "{untouched}");
    }
    // One fill per request.
    let again = world.agent_acts(&id, SurfaceAction::FillPayment).await;
    assert!(matches!(again, Err(ServerError::Conflict(_))), "{again:?}");
    // The agent submits the order through the page's own form: the card number
    // reaches the shop from the page, not from anything the agent held.
    world
        .agent_acts_ok(
            &id,
            SurfaceAction::Click {
                selector: "#pay-now".into(),
            },
        )
        .await;
    let posts = world.shop.posts();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(
        posts[0].body.contains(&format!("card={CARD}")),
        "{}",
        posts[0].body
    );

    // The payment is audited on the request and on the grant, without a detail.
    let after = world.agent_reads(&id).await;
    let fill_audit: Vec<_> = after
        .audit
        .iter()
        .filter(|e| e.detail.as_deref().unwrap_or_default().contains("payment fields filled"))
        .collect();
    assert_eq!(fill_audit.len(), 1, "{:#?}", after.audit);
    assert!(fill_audit[0].detail.as_deref().unwrap().contains(METHOD));
    let grants = ah_rest_server::handlers::session_capabilities::list_capability_grants(
        Extension(world.harness.tenant.clone()),
        Extension(Caller::Person("operator").principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(world.harness.state.clone()),
        Query(ah_rest_api_contract::CapabilityGrantQuery {
            session_id: Some(session.clone()),
            status: None,
        }),
    )
    .await
    .expect("grants")
    .0
    .items;
    assert!(
        grants[0].audit.iter().any(|e| e
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("payment fields filled")),
        "the grant's audit has the payment: {:#?}",
        grants[0].audit
    );

    // Over the cap: not covered, so an approval request a person decides; the
    // agent's attempt to have Agent Harbor fill it is refused, and the page
    // stays empty.
    world.peek.navigate(&world.shop.url("/checkout")).await.unwrap();
    let over = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 99_900),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PersonConfirms,
                Some(METHOD),
            )),
        )
        .await
        .expect("raise the over-cap payment");
    assert_eq!(
        over.status,
        LoginStatus::Pending,
        "over the cap a person decides"
    );
    assert!(over.covered_by.is_none());
    let outcome = world.agent_acts(&over.id, SurfaceAction::FillPayment).await;
    assert!(refused(&outcome), "{outcome:?}");
    assert_eq!(
        world.value("#cc").await,
        "",
        "an over-cap payment is never filled"
    );

    // To another payee: the same.
    let other_payee = world
        .agent_raises_with(
            payment(SHOP_HOST, "Other Seller", 1_000),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PersonConfirms,
                Some(METHOD),
            )),
        )
        .await
        .expect("raise the other-payee payment");
    assert_eq!(
        other_payee.status,
        LoginStatus::Pending,
        "another payee: a person decides"
    );
    let outcome = world.agent_acts(&other_payee.id, SurfaceAction::FillPayment).await;
    assert!(refused(&outcome), "{outcome:?}");
    assert_eq!(world.value("#cc").await, "");
    // Neither refusal was a silent one.
    for request in [&over, &other_payee] {
        let audit = world.audit_of(&request.id).await;
        assert!(
            audit.iter().any(|e| e.event == ApprovalAuditEvent::Refused
                && e.detail.as_deref().unwrap_or_default().contains("fill payment")),
            "{:#?}",
            audit
        );
    }
    // And a person's approval of an over-cap payment is her paying on the
    // surface: Agent Harbor does not fill it afterwards.
    world.harness.person_holds(&[RequestCategory::SpendApprove]);
    world
        .harness
        .decide(&Caller::Person("person-1"), &over.id, approve(None))
        .await
        .expect("approve");
    let closed = world.agent_acts(&over.id, SurfaceAction::FillPayment).await;
    assert!(
        matches!(closed, Err(ServerError::Conflict(_))),
        "{closed:?}"
    );

    // --- the details reached none of the agent's channels -------------------------
    let session_events = world
        .harness
        .state
        .session_store
        .get_session_events(&session)
        .await
        .expect("events");
    let store = LoginRequestStore::new(world.harness.state.db.as_ref(), &world.harness.tenant);
    let rows = store.list(&LoginRequestFilter::default()).await.expect("rows");
    let registry = {
        let mut text = String::new();
        for entry in std::fs::read_dir(ah_domain_types::login_surface::registry_dir())
            .unwrap()
            .flatten()
        {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
        text
    };
    let logs = String::from_utf8_lossy(&captured_logs().lock().unwrap()).to_string();
    let channels: Vec<(&str, String)> = vec![
        // What the model is shown: every answer the agent's credential got.
        ("the agent's responses", world.agent_saw()),
        // What was delivered into its session (and so into its transcript).
        (
            "messages delivered to the session",
            world.harness.controller.injected_for(&session).join("\n"),
        ),
        (
            "the session's events",
            serde_json::to_string(&session_events).unwrap(),
        ),
        // What was stored.
        (
            "the stored requests and grants",
            serde_json::to_string(&rows).unwrap(),
        ),
        ("the surface registry", registry),
        // What was logged.
        ("the server's logs", logs.clone()),
    ];
    for (channel, text) in &channels {
        assert!(
            !text.is_empty() || *channel == "the surface registry",
            "{channel} is empty: the check would be vacuous"
        );
        for secret in [CARD, CARD_SPACED, HOLDER, IBAN] {
            assert!(!text.contains(secret), "{channel} carries '{secret}'");
        }
    }
    // The checks are not vacuous: the logs and the agent's answers do carry
    // the request ids and the payee, and the secret *is* where it belongs.
    assert!(channels[0].1.contains(PAYEE) && channels[0].1.contains("card number"));
    assert!(
        logs.contains("surface") || logs.contains("approval") || logs.contains("ah_audit"),
        "the log capture saw the server"
    );
    assert_eq!(
        world.value("#cc").await,
        "",
        "the page was reset for the over-cap request"
    );

    // Recording: the surface's window carries the identity the screen capture
    // never records (`approval_surface_not_recorded` in ah-screen-activity).
    let window = ah_screen_activity::exclusions::approval_surface_app_id(&id);
    assert!(
        ah_screen_activity::exclusions::ExclusionPolicy::always_on()
            .is_approval_surface(&[window.as_str()])
    );
}

impl World {
    /// An agent's action that must succeed.
    async fn agent_acts_ok(&self, id: &str, action: SurfaceAction) -> SurfaceActionResult {
        self.agent_acts(id, action).await.unwrap_or_else(|e| panic!("{e}"))
    }
}

// ---------------------------------------------------------------------------
// The vault fill's own refusals

#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn vault_payment_fill_refuses_the_wrong_site_a_missing_store_and_a_foreign_form() {
    let mut world = World::new().await;
    let session = world.harness.parked_session().await;
    world.harness.grant_payment(&session, 5_000, &[PAYEE], &[SHOP_HOST]).await;

    // No payment method store on this server: the fill is unavailable, not silent.
    let request = world
        .agent_raises_with(
            payment(SHOP_HOST, PAYEE, 4_200),
            &session,
            Some(world.surface(
                "/checkout",
                ApprovalCompletion::PersonConfirms,
                Some(METHOD),
            )),
        )
        .await
        .expect("raise");
    assert_eq!(request.status, LoginStatus::Completed);
    let unavailable = world.agent_acts(&request.id, SurfaceAction::FillPayment).await;
    assert!(
        matches!(unavailable, Err(ServerError::ServiceUnavailable(_))),
        "{unavailable:?}"
    );
    assert_eq!(world.value("#cc").await, "");

    // A store without that method: unavailable too, and the claim is released
    // (the next call is not a "already filled").
    world.with_vault(&PaymentMethod {
        id: "another".into(),
        ..card()
    });
    let missing = world.agent_acts(&request.id, SurfaceAction::FillPayment).await;
    assert!(
        matches!(missing, Err(ServerError::ServiceUnavailable(_))),
        "{missing:?}"
    );

    // The method exists, but the agent moved the surface to another site: the
    // fill is bound to the site the payment was made for.
    world.with_vault(&card());
    let elsewhere = format!(
        "http://{OTHER_HOST}:{}/checkout",
        world.shop.url("/").rsplit(':').next().unwrap().trim_end_matches('/')
    );
    world
        .agent_acts_ok(&request.id, SurfaceAction::Navigate { url: elsewhere })
        .await;
    let wrong_site = world.agent_acts(&request.id, SurfaceAction::FillPayment).await;
    assert!(refused(&wrong_site), "{wrong_site:?}");
    assert_eq!(
        world.value("#cc").await,
        "",
        "nothing was entered on the other site"
    );

    // The form posts to another origin than the page: refused before anything is entered.
    world
        .agent_acts_ok(
            &request.id,
            SurfaceAction::Navigate {
                url: world.shop.url("/checkout-evil"),
            },
        )
        .await;
    let foreign = world.agent_acts(&request.id, SurfaceAction::FillPayment).await;
    assert!(refused(&foreign), "{foreign:?}");
    assert_eq!(world.value("#cc").await, "");

    // Back on the shop's own form, the fill works (the refusals released the claim).
    world
        .agent_acts_ok(
            &request.id,
            SurfaceAction::Navigate {
                url: world.shop.url("/checkout"),
            },
        )
        .await;
    let ok = world.agent_acts_ok(&request.id, SurfaceAction::FillPayment).await;
    assert!(ok.filled.contains(&"card number".to_string()));
    assert_eq!(world.value("#cc").await, CARD);
}
