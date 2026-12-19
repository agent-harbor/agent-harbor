// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval requests on the login-request substrate (APR-AREQ1, APR-AREQ2 and
//! APR-AREQ4 of `specs/Interactive-Login-Requests.md`; milestone AQ2 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! These drive the real handlers over the real `LoginRequestStore` (a durable
//! SQLite record), the real `DatabaseSessionStore` and the real REST-side
//! delivery wiring (`session_delivery.rs`). Only the live-delivery backend
//! (`TaskController`) is a recording double, so the tests can observe whether
//! and what a parked session was resumed with, and the grantee resolver is the
//! test-support stub, so a caller's grants are what the test says they are.
//! Counterparties, templates and texts are synthetic.
//!
//! @tag approval-requests
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{CreateApprovalRequestParams, LoginRequestStore, RequestKind, TenantContext};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalDecisionRequest, ApprovalDetail, ApprovalEvidence,
    ApprovalListQuery, ApprovalOutcome, ApprovalRequest, ApprovalStep, ApprovalStepKind,
    ApprovalVerdict, Capability, CapabilityGrant, CapabilityGrantList, CapabilityGrantQuery,
    CapabilityLimits, CapabilityPolicy, CapabilityPolicyBody, CeilingEntry, CreateApprovalRequest,
    CreateCapabilityGrants, CreateTaskRequest, GrantSpec, LoginStatus, MessageTemplate,
    OutputConfig, PeriodCap, PolicyScope, RepoConfig, RepoMode, RevokeCapabilityGrant,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus, WithdrawApprovalRequest,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approvals::{
    create_approval_request, decide_approval_request, get_approval_request, list_approval_requests,
    run_granted_step_sweep_at, withdraw_approval_request,
};
use ah_rest_server::handlers::capability_policy::{
    get_capability_policy, get_session_capability_policy, patch_capability_policy,
    put_capability_policy,
};
use ah_rest_server::handlers::connector_catalog::ServedCapabilityRegistry;
use ah_rest_server::handlers::login::run_login_request_expiry_sweep_at;
use ah_rest_server::handlers::session_capabilities::{
    create_capability_grants, list_capability_grants, revoke_capability_grant,
};
use ah_rest_server::inbox::WaitFold;
use ah_rest_server::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use ah_rest_server::models::SessionStore;
use ah_rest_server::sdk_auth::SdkAuthContext;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::{Extension, Json};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;
#[path = "common/person_presence.rs"]
mod person_presence;

// ---------------------------------------------------------------------------
// Harness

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
    /// The person's UI credential (the desktop app's token): with the
    /// operating system's confirmation, which the stand-in gives, it is the
    /// person credential a decision needs (APR-AREQ6).
    ui_token: String,
    /// The operating system's prompt the person answers.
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
        // A host where the person confirms every prompt (APR-AREQ6), so these
        // tests decide as the person does; `approval_person_credential.rs`
        // covers the refusals.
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

    /// The headers of `caller`'s request: a person's carry the UI credential
    /// of the person's desktop app; an agent has none.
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

    /// A session persisted under `task` (the task row is created on first
    /// use), the way a launched task's session is: an agent's SDK token scoped
    /// to `task` owns it, and an agent of another task does not.
    async fn task_session(&self, task: &str) -> String {
        let store = &self.state.session_store;
        // The task row exists once; creating it again is a harmless refusal,
        // and a real failure shows when the session is inserted below.
        let _ = ah_local_db::TaskStore::new(self.state.db.pool(), &self.tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(task.to_string())),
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
            .insert_session(internal, Some(task.to_string()), None)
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

fn message_step(template: Option<&str>, counterparty: &str, text: &str) -> ApprovalStep {
    ApprovalStep {
        kind: ApprovalStepKind::Message,
        summary: format!("Send a message to {counterparty}"),
        counterparty: Some(counterparty.to_string()),
        template: template.map(str::to_string),
        template_fields: None,
        rendered_from_template: false,
        text: Some(text.to_string()),
        details: vec![ApprovalDetail {
            label: "subject".into(),
            value: "Enquiry".into(),
        }],
        site: None,
        amount_minor: None,
        currency: None,
    }
}

/// A message step the agent leaves to Agent Harbor to render: the approved
/// template's name and its field values, no text of the agent's.
fn template_step(template: &str, counterparty: &str) -> ApprovalStep {
    let mut step = message_step(Some(template), counterparty, "");
    step.text = None;
    step.template_fields = Some(
        [("seller", "Seller A"), ("item", "two GPU servers")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    step
}

/// The approved templates the tests' workspace policy defines.
fn approved_templates() -> std::collections::BTreeMap<String, MessageTemplate> {
    [
        (
            "intro-quote",
            "Dear {{seller}}, we would like a quote for {{item}}.",
        ),
        (
            "follow-up",
            "Dear {{seller}}, a reminder about our request for {{item}}.",
        ),
    ]
    .into_iter()
    .map(|(name, body)| {
        (
            name.to_string(),
            MessageTemplate {
                body: body.to_string(),
                subject: None,
            },
        )
    })
    .collect()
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

fn approve(edited: Option<&str>) -> ApprovalDecisionRequest {
    ApprovalDecisionRequest {
        decision: ApprovalVerdict::Approve,
        edited_text: edited.map(str::to_string),
        reason: None,
    }
}

fn audit_events(request: &ApprovalRequest) -> Vec<ApprovalAuditEvent> {
    request.audit.iter().map(|entry| entry.event).collect()
}

// ---------------------------------------------------------------------------
// The four milestone tests

/// An agent raises a request for a message to a new counterparty. Its session
/// stays parked while the request is pending; a person holding
/// `publication.approve` edits the text and approves, and the session resumes
/// with the approved (edited) text and nothing else.
#[tokio::test]
async fn approval_request_blocks_until_person_approves() {
    let mut log = FailureLog::new("approval-requests", "blocks-until-person-approves");
    let harness = Harness::new().await;
    let session_id = harness.parked_session().await;
    let original = "Hello, we would like a quote for the listed server.";
    let edited = "Hello, could you send a quote for the listed server and its delivery terms?";

    let raised = harness
        .agent_raises(request_for(
            message_step(None, "seller-a@example.test", original),
            Some(session_id.clone()),
        ))
        .await
        .expect("raise");
    log.record(format_args!("raised={raised:?}"));
    assert_eq!(raised.status, LoginStatus::Pending);
    assert_eq!(raised.category, "publication.approve");
    assert_eq!(
        raised.step.text.as_deref(),
        Some(original),
        "the exact text is shown"
    );
    assert_eq!(
        raised.evidence.len(),
        1,
        "the evidence travels with the request"
    );
    assert_eq!(raised.session_id.as_deref(), Some(session_id.as_str()));
    assert!(
        raised.expires_at.is_some(),
        "the request shows when it expires"
    );
    assert_eq!(audit_events(&raised), vec![ApprovalAuditEvent::Raised]);

    // Blocked: the session is still parked, nothing was handed to it, and the
    // requester polling the resource sees `Pending`.
    assert_eq!(harness.status_of(&session_id).await, SessionStatus::Paused);
    assert!(harness.controller.injected_for(&session_id).is_empty());
    assert!(harness.controller.resumed().is_empty());
    let polled = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.expect("poll");
    assert_eq!(polled.status, LoginStatus::Pending);
    assert!(polled.decision.is_none());

    // A person holding the grant edits the text and approves.
    harness.person_holds(&[RequestCategory::PublicationApprove]);
    let decided = harness
        .decide(
            &Caller::Person("person-1"),
            &raised.id,
            approve(Some(edited)),
        )
        .await
        .expect("decide");
    log.record(format_args!("decided={decided:?}"));
    assert_eq!(decided.status, LoginStatus::Completed);
    let decision = decided.decision.as_ref().expect("decision recorded");
    assert_eq!(decision.outcome, ApprovalOutcome::Approved);
    assert_eq!(decision.decided_by, "person-1");
    assert!(decision.edited);
    assert_eq!(decision.approved_text.as_deref(), Some(edited));
    assert_eq!(
        audit_events(&decided),
        vec![
            ApprovalAuditEvent::Raised,
            ApprovalAuditEvent::EditedAndApproved
        ]
    );
    let approval_entry = decided.audit.last().unwrap();
    assert_eq!(approval_entry.actor.as_deref(), Some("person-1"));
    assert_eq!(approval_entry.grant.as_deref(), Some("publication.approve"));

    // The session resumed through `Session::deliver` with the edited text.
    assert_eq!(harness.status_of(&session_id).await, SessionStatus::Running);
    let injected = harness.controller.injected_for(&session_id);
    assert_eq!(injected.len(), 1, "exactly one delivery: {injected:?}");
    assert!(
        injected[0].contains(edited),
        "the resumed agent gets the edited text: {injected:?}"
    );
    assert!(
        !injected[0].contains(original),
        "the agent's original text is not what it may send: {injected:?}"
    );
    assert_eq!(harness.controller.resumed(), vec![session_id.clone()]);
    let events = harness.state.session_store.get_session_events(&session_id).await.unwrap();
    assert!(
        events.iter().any(|event| matches!(event, SessionEvent::Log(l)
            if String::from_utf8_lossy(&l.message).contains(edited))),
        "the resumed session consumed the decision: {events:?}"
    );

    // The requester that polls instead sees the same answer.
    let polled = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.expect("poll");
    assert_eq!(polled.status, LoginStatus::Completed);
    assert_eq!(
        polled.decision.unwrap().approved_text.as_deref(),
        Some(edited)
    );

    // A decided request cannot be decided again.
    let again = harness.decide(&Caller::Person("person-1"), &raised.id, approve(None)).await;
    assert!(matches!(again, Err(ServerError::Conflict(_))), "{again:?}");
}

/// A rejection needs a reason, completes the request without an approved text,
/// and tells the parked session not to take the step.
#[tokio::test]
async fn approval_request_rejection_carries_its_reason() {
    let harness = Harness::new().await;
    let session_id = harness.parked_session().await;
    let raised = harness
        .agent_raises(request_for(
            message_step(None, "seller-b@example.test", "Hello."),
            Some(session_id.clone()),
        ))
        .await
        .expect("raise");

    let no_reason = ApprovalDecisionRequest {
        decision: ApprovalVerdict::Reject,
        edited_text: None,
        reason: None,
    };
    let refused = harness.decide(&Caller::Person("person-1"), &raised.id, no_reason).await;
    assert!(
        matches!(refused, Err(ServerError::BadRequest(_))),
        "{refused:?}"
    );
    assert_eq!(
        harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.unwrap().status,
        LoginStatus::Pending,
        "a malformed decision leaves the request pending"
    );

    let rejected = harness
        .decide(
            &Caller::Person("person-1"),
            &raised.id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Reject,
                edited_text: None,
                reason: Some("counterparty not vetted".into()),
            },
        )
        .await
        .expect("reject");
    assert_eq!(rejected.status, LoginStatus::Completed);
    let decision = rejected.decision.unwrap();
    assert_eq!(decision.outcome, ApprovalOutcome::Rejected);
    assert_eq!(decision.reason.as_deref(), Some("counterparty not vetted"));
    assert!(decision.approved_text.is_none());
    let injected = harness.controller.injected_for(&session_id);
    assert_eq!(injected.len(), 1);
    assert!(injected[0].contains("rejected") && injected[0].contains("counterparty not vetted"));
}

/// An approval attempted with an agent's credentials, or by a person without
/// the grant, is refused and audited; the request stays pending and the parked
/// session is not resumed.
#[tokio::test]
async fn approval_request_refuses_agent_approver() {
    let mut log = FailureLog::new("approval-requests", "refuses-agent-approver");
    let harness = Harness::new().await;
    let session_id = harness.parked_session().await;
    let raised = harness
        .agent_raises(request_for(
            message_step(None, "seller-a@example.test", "Hello."),
            Some(session_id.clone()),
        ))
        .await
        .expect("raise");

    // 1. The raising agent's own credential (an SDK token) cannot approve it,
    //    even though the stub would resolve a holder of the grant.
    harness.person_holds(&[RequestCategory::PublicationApprove]);
    let by_agent = harness.decide(&Caller::Agent(AGENT_TASK), &raised.id, approve(None)).await;
    log.record(format_args!("by_agent={by_agent:?}"));
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );

    // 2. Nor can another agent's (an SDK token of another task cannot even see
    //    the request).
    let by_other_agent =
        harness.decide(&Caller::Agent("task-other"), &raised.id, approve(None)).await;
    assert!(
        matches!(by_other_agent, Err(ServerError::NotFound(_))),
        "{by_other_agent:?}"
    );

    // 3. A principal carrying the agent role is an agent too: it cannot see a
    //    request it did not raise, and is refused on one it did.
    let by_agent_role = harness
        .decide(
            &Caller::PersonWithAgentRole("bot-1"),
            &raised.id,
            approve(None),
        )
        .await;
    assert!(
        matches!(by_agent_role, Err(ServerError::NotFound(_))),
        "{by_agent_role:?}"
    );
    let bot_request = create_approval_request(
        Extension(harness.tenant.clone()),
        Extension(Caller::PersonWithAgentRole("bot-1").principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Json(request_for(
            message_step(None, "seller-b@example.test", "Hello."),
            None,
        )),
    )
    .await
    .expect("the agent JWT raises its own request")
    .0;
    let by_own_raiser = harness
        .decide(
            &Caller::PersonWithAgentRole("bot-1"),
            &bot_request.id,
            approve(None),
        )
        .await;
    assert!(
        matches!(by_own_raiser, Err(ServerError::Forbidden(_))),
        "{by_own_raiser:?}"
    );

    // 4. A person without any grant is refused.
    harness.person_holds(&[]);
    let by_ungranted = harness.decide(&Caller::Person("person-2"), &raised.id, approve(None)).await;
    assert!(
        matches!(by_ungranted, Err(ServerError::Forbidden(_))),
        "{by_ungranted:?}"
    );

    // 5. A person holding a different category is refused.
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let by_wrong_grant =
        harness.decide(&Caller::Person("person-3"), &raised.id, approve(None)).await;
    assert!(
        matches!(by_wrong_grant, Err(ServerError::Forbidden(_))),
        "{by_wrong_grant:?}"
    );

    // The request is untouched: still pending, no decision, nothing delivered.
    let after = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.expect("get");
    log.record(format_args!("after={after:?}"));
    assert_eq!(after.status, LoginStatus::Pending);
    assert!(after.decision.is_none());
    assert_eq!(harness.status_of(&session_id).await, SessionStatus::Paused);
    assert!(harness.controller.injected_for(&session_id).is_empty());

    // Every refusal is audited with who tried; the other agents', which could
    // not see the request at all, are not on it.
    let refusals: Vec<_> = after
        .audit
        .iter()
        .filter(|entry| entry.event == ApprovalAuditEvent::Refused)
        .map(|entry| (entry.actor.clone().unwrap(), entry.actor_kind))
        .collect();
    assert_eq!(
        refusals,
        vec![
            (
                "agent:acq-agent".to_string(),
                ah_rest_api_contract::ApprovalActorKind::Agent
            ),
            (
                "person-2".to_string(),
                ah_rest_api_contract::ApprovalActorKind::Person
            ),
            (
                "person-3".to_string(),
                ah_rest_api_contract::ApprovalActorKind::Person
            ),
        ],
        "audit: {:?}",
        after.audit
    );

    // Control: the same request, decided by a person holding the grant, goes
    // through, so the refusals above were about the caller and nothing else.
    harness.person_holds(&[RequestCategory::PublicationApprove]);
    let approved = harness
        .decide(&Caller::Person("person-1"), &raised.id, approve(None))
        .await
        .expect("a person with the grant approves");
    assert_eq!(approved.status, LoginStatus::Completed);
}

/// A request past its expiry becomes `Expired` and the waiting session observes
/// it; a withdrawn request is `Withdrawn`, and neither can be decided after.
#[tokio::test]
async fn approval_request_expires_and_withdraws() {
    let mut log = FailureLog::new("approval-requests", "expires-and-withdraws");
    let harness = Harness::new().await;

    // --- Expiry, found by the sweep ---
    let session_id = harness.parked_session().await;
    let raised = harness
        .agent_raises(request_for(
            message_step(None, "seller-a@example.test", "Hello."),
            Some(session_id.clone()),
        ))
        .await
        .expect("raise");
    // A sweep before the expiry leaves it alone.
    assert!(run_login_request_expiry_sweep_at(&harness.state, in_hours(1)).await.is_empty());
    assert_eq!(
        harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.unwrap().status,
        LoginStatus::Pending
    );
    // A sweep after it expires the request and releases the waiting session.
    let expired_ids = run_login_request_expiry_sweep_at(&harness.state, in_hours(48)).await;
    log.record(format_args!("expired_ids={expired_ids:?}"));
    assert_eq!(expired_ids, vec![raised.id.clone()]);
    let expired = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.unwrap();
    assert_eq!(expired.status, LoginStatus::Expired);
    assert!(expired.completed_at.is_some());
    assert_eq!(
        audit_events(&expired),
        vec![ApprovalAuditEvent::Raised, ApprovalAuditEvent::Expired]
    );
    assert_eq!(harness.status_of(&session_id).await, SessionStatus::Running);
    let injected = harness.controller.injected_for(&session_id);
    assert_eq!(injected.len(), 1);
    assert!(
        injected[0].contains("expired") && injected[0].contains("not approved"),
        "{injected:?}"
    );

    // An expired request cannot be approved late.
    let late = harness.decide(&Caller::Person("person-1"), &raised.id, approve(None)).await;
    assert!(matches!(late, Err(ServerError::Conflict(_))), "{late:?}");

    // --- Expiry, found by the requester's own read (no sweep needed) ---
    let store = LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant);
    let lapsed_session = harness.parked_session().await;
    let lapsed = store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::Approval,
            task_id: Some(AGENT_TASK.to_string()),
            session_id: Some(lapsed_session.clone()),
            owner: Some("agent:acq-agent".into()),
            approval: serde_json::to_value(ah_rest_api_contract::ApprovalDocument {
                category: "publication.approve".into(),
                step: message_step(None, "seller-c@example.test", "Hello."),
                evidence: vec![],
                requested_by: Some("agent:acq-agent".into()),
                surface: None,
                decision: None,
                covered_by: None,
                pending_grant: None,
                pending_policy: None,
                also_requires: vec![],
                also_covered_by: vec![],
                order: None,
                audit: vec![],
            })
            .unwrap(),
            expires_at: Some("2020-01-01T00:00:00.000Z".into()),
        })
        .await
        .expect("create lapsed");
    let seen = harness.get(&Caller::Agent(AGENT_TASK), &lapsed.id.0.to_string()).await.unwrap();
    assert_eq!(
        seen.status,
        LoginStatus::Expired,
        "a read past the expiry sees Expired"
    );
    assert_eq!(harness.controller.injected_for(&lapsed_session).len(), 1);

    // --- Withdrawal by the requester ---
    let waiting_session = harness.parked_session().await;
    let to_withdraw = harness
        .agent_raises(request_for(
            message_step(None, "seller-d@example.test", "Hello."),
            Some(waiting_session.clone()),
        ))
        .await
        .expect("raise");
    let withdrawn = harness.withdraw(&Caller::Agent(AGENT_TASK), &to_withdraw.id).await.unwrap();
    assert_eq!(withdrawn.status, LoginStatus::Withdrawn);
    assert_eq!(
        audit_events(&withdrawn),
        vec![ApprovalAuditEvent::Raised, ApprovalAuditEvent::Withdrawn]
    );
    assert_eq!(
        withdrawn.audit.last().unwrap().actor.as_deref(),
        Some("agent:acq-agent")
    );
    let decide_withdrawn = harness
        .decide(&Caller::Person("person-1"), &to_withdraw.id, approve(None))
        .await;
    assert!(
        matches!(decide_withdrawn, Err(ServerError::Conflict(_))),
        "{decide_withdrawn:?}"
    );
    let again = harness.withdraw(&Caller::Agent(AGENT_TASK), &to_withdraw.id).await;
    assert!(matches!(again, Err(ServerError::Conflict(_))), "{again:?}");
    assert!(
        harness.controller.injected_for(&waiting_session).is_empty(),
        "the requester's own withdrawal needs no delivery"
    );

    // --- Withdrawal by a person releases the parked session ---
    let person_session = harness.parked_session().await;
    let cancelled = harness
        .agent_raises(request_for(
            message_step(None, "seller-e@example.test", "Hello."),
            Some(person_session.clone()),
        ))
        .await
        .expect("raise");
    let by_person = harness.withdraw(&Caller::Person("person-1"), &cancelled.id).await.unwrap();
    assert_eq!(by_person.status, LoginStatus::Withdrawn);
    let injected = harness.controller.injected_for(&person_session);
    assert_eq!(injected.len(), 1);
    assert!(injected[0].contains("withdrawn"), "{injected:?}");

    // The listing filters by status.
    let list = list_approval_requests(
        Extension(harness.tenant.clone()),
        Extension(RequestPrincipal::default()),
        Extension(AuthenticatedTenantPrincipal::default()),
        Some(Extension(agent_context(AGENT_TASK))),
        State(harness.state.clone()),
        Query(ApprovalListQuery {
            status: Some("withdrawn".into()),
            session_id: None,
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(list.total, 2);
}

// ---------------------------------------------------------------------------
// Edges of the request itself

#[tokio::test]
async fn approval_request_validation_and_text_editing_rules() {
    let harness = Harness::new().await;

    // An expiry is required and must lie ahead.
    let mut past = request_for(message_step(None, "seller-a@example.test", "Hello."), None);
    past.expires_at = "2020-01-01T00:00:00Z".into();
    assert!(matches!(
        harness.agent_raises(past).await,
        Err(ServerError::BadRequest(_))
    ));
    let mut garbled = request_for(message_step(None, "seller-a@example.test", "Hello."), None);
    garbled.expires_at = "tomorrow".into();
    assert!(matches!(
        harness.agent_raises(garbled).await,
        Err(ServerError::BadRequest(_))
    ));

    // A category outside the three a step can name is refused.
    let mut wrong = request_for(message_step(None, "seller-a@example.test", "Hello."), None);
    wrong.category = "org.change".into();
    assert!(matches!(
        harness.agent_raises(wrong).await,
        Err(ServerError::BadRequest(_))
    ));

    // A message step shows its exact text and recipient.
    let mut no_text = message_step(None, "seller-a@example.test", "Hello.");
    no_text.text = None;
    assert!(matches!(
        harness.agent_raises(request_for(no_text, None)).await,
        Err(ServerError::BadRequest(_))
    ));

    // A step without text (a payment) cannot be edited, but can be approved.
    let payment = ApprovalStep {
        kind: ApprovalStepKind::Payment,
        summary: "Pay the invoice".into(),
        counterparty: Some("payee-1".into()),
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: vec![
            ApprovalDetail {
                label: "amount".into(),
                value: "100.00".into(),
            },
            ApprovalDetail {
                label: "reference".into(),
                value: "INV-1".into(),
            },
        ],
        site: None,
        amount_minor: Some(10_000),
        currency: Some("EUR".into()),
    };
    let mut spend = request_for(payment, None);
    spend.category = "spend.approve".into();
    let raised = harness.agent_raises(spend).await.expect("raise payment");
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let edited = harness
        .decide(&Caller::Person("person-1"), &raised.id, approve(Some("x")))
        .await;
    assert!(
        matches!(edited, Err(ServerError::BadRequest(_))),
        "{edited:?}"
    );
    let approved = harness
        .decide(&Caller::Person("person-1"), &raised.id, approve(None))
        .await
        .expect("approve payment");
    assert_eq!(approved.status, LoginStatus::Completed);
    assert!(approved.decision.unwrap().approved_text.is_none());

    // Approving a text step unchanged is `approved`, not `edited`.
    harness.person_holds(&[RequestCategory::PublicationApprove]);
    let raised = harness
        .agent_raises(request_for(
            message_step(None, "seller-a@example.test", "Hello."),
            None,
        ))
        .await
        .unwrap();
    let same = harness
        .decide(
            &Caller::Person("person-1"),
            &raised.id,
            approve(Some("Hello.")),
        )
        .await
        .unwrap();
    assert!(!same.decision.as_ref().unwrap().edited);
    assert_eq!(
        same.audit.last().unwrap().event,
        ApprovalAuditEvent::Approved
    );

    // The login routes never see an approval request: its id is not a login.
    let store = LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant);
    let id = ah_local_db::LoginRequestId(raised.id.parse().unwrap());
    assert!(store.get(id).await.unwrap().is_some());
    assert!(store.get_login(id).await.unwrap().is_none());
}

// ---------------------------------------------------------------------------
// Session capabilities (APR-AREQ4)

const A: &str = "seller-a@example.test";
const B: &str = "seller-b@example.test";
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

impl Harness {
    async fn put_policy(
        &self,
        caller: &Caller,
        scope: &str,
        body: CapabilityPolicyBody,
    ) -> Result<CapabilityPolicy, ServerError> {
        // Boxed: these handlers' futures are large in a debug build, and
        // inline they overflow the 2 MiB test thread (see
        // issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org).
        Box::pin(put_capability_policy(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(scope.to_string()),
            axum::extract::Query(Default::default()),
            self.headers(caller),
            Json(ah_rest_api_contract::CapabilityPolicyUpdate::from(body)),
        ))
        .await
        .map(|json| json.0)
    }

    async fn policies(&self) -> Vec<CapabilityPolicy> {
        get_capability_policy(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(Default::default()),
        )
        .await
        .expect("policies")
        .0
    }

    async fn grant(
        &self,
        caller: &Caller,
        body: CreateCapabilityGrants,
    ) -> Result<CapabilityGrantList, ServerError> {
        // Boxed, as in `put_policy`.
        Box::pin(create_capability_grants(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            self.headers(caller),
            Json(body),
        ))
        .await
        .map(|json| json.0)
    }

    async fn grant_specs(
        &self,
        session_id: &str,
        grants: Vec<GrantSpec>,
    ) -> Result<CapabilityGrantList, ServerError> {
        self.grant(
            &Caller::Person("operator"),
            CreateCapabilityGrants {
                session_id: session_id.to_string(),
                profile: None,
                grants,
            },
        )
        .await
    }

    async fn grants_of(&self, session_id: &str) -> Vec<CapabilityGrant> {
        list_capability_grants(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(CapabilityGrantQuery {
                session_id: Some(session_id.to_string()),
                status: None,
            }),
        )
        .await
        .expect("grants")
        .0
        .items
    }

    async fn revoke(&self, caller: &Caller, id: &str) -> Result<CapabilityGrant, ServerError> {
        revoke_capability_grant(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            Some(Json(RevokeCapabilityGrant {
                reason: Some("done".into()),
            })),
        )
        .await
        .map(|json| json.0)
    }

    /// A message to `counterparty` from `template`, raised for `session`.
    async fn message(
        &self,
        session: &str,
        template: Option<&str>,
        counterparty: &str,
    ) -> ApprovalRequest {
        self.agent_raises(request_for(
            message_step(template, counterparty, "Dear seller, a quote please."),
            Some(session.to_string()),
        ))
        .await
        .expect("raise a message")
    }

    /// A message to `counterparty` that Agent Harbor renders from the approved
    /// `template` and the field values below, raised for `session`.
    async fn message_from_template(
        &self,
        session: &str,
        template: &str,
        counterparty: &str,
    ) -> Result<ApprovalRequest, ServerError> {
        self.agent_raises(request_for(
            template_step(template, counterparty),
            Some(session.to_string()),
        ))
        .await
    }

    /// An ordinary session (not parked) for tests that only need an id.
    async fn session(&self) -> String {
        // Boxed: the long scenario tests await this many times, and an inlined
        // future would grow their stack past the test thread's.
        Box::pin(self.task_session(AGENT_TASK)).await
    }

    async fn operator_ceiling(&self, ceiling: Vec<CeilingEntry>) {
        self.person_holds(&operator_grants());
        self.put_policy(
            &Caller::Person("operator"),
            "workspace",
            CapabilityPolicyBody {
                ceiling,
                templates: approved_templates(),
                ..Default::default()
            },
        )
        .await
        .expect("set the workspace ceiling");
    }
}

/// A grant for messaging counterparties {A, B} from template T lets T go to A
/// without an approval request, raises one for T to C and for another text to
/// A, stops covering after revocation, and nothing is granted by default.
#[tokio::test]
async fn capability_grant_covers_only_its_limits() {
    let mut log = FailureLog::new("approval-requests", "capability-grant-limits");
    let harness = Harness::new().await;
    let session = harness.session().await;
    let other_session = harness.session().await;
    harness
        .operator_ceiling(vec![
            ceiling(
                Capability::MessageApproved,
                CapabilityLimits {
                    counterparties: names(&[A, B, C]),
                    templates: names(&["intro-quote", "follow-up"]),
                    ..limits()
                },
            ),
            ceiling(
                Capability::Pay,
                CapabilityLimits {
                    max_per_step_minor: Some(50_000),
                    period_cap: Some(PeriodCap {
                        max_minor: 100_000,
                        window_seconds: 30 * 86_400,
                    }),
                    currency: Some("EUR".into()),
                    counterparties: names(&["payee-1", "payee-2"]),
                    ..limits()
                },
            ),
        ])
        .await;

    // Nothing is granted by default: the same step needs a person.
    let before = harness.message_from_template(&session, "intro-quote", A).await.unwrap();
    assert_eq!(before.status, LoginStatus::Pending);
    assert!(before.covered_by.is_none() && before.pending_grant.is_none());

    // Only a person holding the capability's grant can grant it.
    let message_grant = || {
        spec(
            Capability::MessageApproved,
            CapabilityLimits {
                counterparties: names(&[A, B]),
                templates: names(&["intro-quote"]),
                ..limits()
            },
            Some(0),
        )
    };
    let by_agent = harness
        .grant(
            &Caller::Agent(AGENT_TASK),
            CreateCapabilityGrants {
                session_id: session.clone(),
                profile: None,
                grants: vec![message_grant()],
            },
        )
        .await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let wrong_grant = harness.grant_specs(&session, vec![message_grant()]).await;
    assert!(
        matches!(wrong_grant, Err(ServerError::Forbidden(_))),
        "{wrong_grant:?}"
    );
    assert!(
        harness.grants_of(&session).await.is_empty(),
        "a refused grant leaves no record"
    );
    harness.person_holds(&operator_grants());

    let granted = harness.grant_specs(&session, vec![message_grant()]).await.expect("grant");
    let grant = granted.items[0].clone();
    log.record(format_args!("grant={grant:?}"));
    assert_eq!(grant.status, LoginStatus::Pending);
    assert_eq!(grant.granted_by, "operator");
    assert_eq!(grant.spec.capability, Capability::MessageApproved);
    assert!(
        grant.spec.expires_at.is_some(),
        "a grant carries its expiry"
    );

    // T to A and to B (any case): covered, completed at once (window 0).
    for counterparty in [A.to_uppercase(), B.to_string()] {
        let covered = harness
            .message_from_template(&session, "intro-quote", &counterparty)
            .await
            .unwrap();
        assert_eq!(covered.status, LoginStatus::Completed, "{counterparty}");
        assert_eq!(covered.covered_by.as_deref(), Some(grant.id.as_str()));
        let decision = covered.decision.as_ref().unwrap();
        assert_eq!(
            decision.decided_by,
            format!("capability-grant:{}", grant.id)
        );
        assert_eq!(
            decision.approved_text.as_deref(),
            Some("Dear Seller A, we would like a quote for two GPU servers."),
            "the text is the template's, rendered by Agent Harbor"
        );
        assert!(covered.step.rendered_from_template);
    }

    // Outside the grant, a person must approve: T to C; another template, or
    // none, to A; another kind of step; another category; another session.
    let to_c = harness.message_from_template(&session, "intro-quote", C).await.unwrap();
    assert_eq!(
        to_c.status,
        LoginStatus::Pending,
        "a counterparty outside the grant"
    );
    let other_template = harness.message_from_template(&session, "follow-up", A).await.unwrap();
    assert_eq!(
        other_template.status,
        LoginStatus::Pending,
        "a template outside the grant"
    );
    let no_template = harness.message(&session, None, A).await;
    assert_eq!(
        no_template.status,
        LoginStatus::Pending,
        "untemplated text is not covered"
    );
    let mut offer = message_step(Some("intro-quote"), A, "Accept.");
    offer.kind = ApprovalStepKind::Offer;
    let offer = harness.agent_raises(request_for(offer, Some(session.clone()))).await.unwrap();
    assert_eq!(
        offer.status,
        LoginStatus::Pending,
        "no capability covers an offer here"
    );
    let mut spend = request_for(
        message_step(Some("intro-quote"), A, "Pay."),
        Some(session.clone()),
    );
    spend.category = "spend.approve".into();
    assert_eq!(
        harness.agent_raises(spend).await.unwrap().status,
        LoginStatus::Pending
    );
    let elsewhere = harness.message_from_template(&other_session, "intro-quote", A).await.unwrap();
    assert_eq!(
        elsewhere.status,
        LoginStatus::Pending,
        "another session holds nothing"
    );

    // Each use is audited on the grant, and only the covered ones.
    let listed = harness.grants_of(&session).await;
    let uses = listed[0].audit.iter().filter(|e| e.event == ApprovalAuditEvent::Used).count();
    assert_eq!(uses, 2, "audit: {:?}", listed[0].audit);
    assert_eq!(listed[0].uses.len(), 2);
    assert_eq!(listed[0].audit[0].event, ApprovalAuditEvent::Granted);

    // Revocation: from then on T to A needs a person again.
    let by_agent = harness.revoke(&Caller::Agent(AGENT_TASK), &grant.id).await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "an agent cannot revoke"
    );
    let revoked = harness.revoke(&Caller::Person("operator"), &grant.id).await.expect("revoke");
    assert_eq!(revoked.status, LoginStatus::Withdrawn);
    assert_eq!(
        revoked.audit.last().unwrap().event,
        ApprovalAuditEvent::Revoked
    );
    let after = harness.message_from_template(&session, "intro-quote", A).await.unwrap();
    assert_eq!(
        after.status,
        LoginStatus::Pending,
        "a revoked grant covers nothing"
    );
    let again = harness.revoke(&Caller::Person("operator"), &grant.id).await;
    assert!(matches!(again, Err(ServerError::Conflict(_))), "{again:?}");

    // A lapsed grant covers nothing, whatever the sweep has recorded.
    let store = LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant);
    let lapsed_session = harness.session().await;
    store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityGrant,
            task_id: None,
            session_id: Some(lapsed_session.clone()),
            owner: Some("operator".into()),
            approval: serde_json::to_value(ah_rest_api_contract::CapabilityGrantDocument {
                spec: spec(Capability::MessageNew, limits(), Some(0)),
                granted_by: "operator".into(),
                source: None,
                uses: vec![],
                audit: vec![],
            })
            .unwrap(),
            expires_at: Some("2020-01-01T00:00:00.000Z".into()),
        })
        .await
        .expect("create a lapsed grant");
    assert_eq!(
        harness.message(&lapsed_session, None, A).await.status,
        LoginStatus::Pending
    );

    // Caps: a payment grant covers payments to its payees within the per-step
    // and period caps, in its currency, with a stated amount.
    let pay_session = harness.session().await;
    harness
        .grant_specs(
            &pay_session,
            vec![spec(
                Capability::Pay,
                CapabilityLimits {
                    max_per_step_minor: Some(50_000),
                    period_cap: Some(PeriodCap {
                        max_minor: 100_000,
                        window_seconds: 30 * 86_400,
                    }),
                    currency: Some("EUR".into()),
                    counterparties: names(&["payee-1"]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("grant payment");
    let pay = |step: ApprovalStep| spend_request(step, &pay_session);
    let first = harness
        .agent_raises(pay(payment_step("payee-1", Some(40_000), "EUR")))
        .await
        .unwrap();
    assert_eq!(first.status, LoginStatus::Completed);
    let second = harness
        .agent_raises(pay(payment_step("payee-1", Some(40_000), "EUR")))
        .await
        .unwrap();
    assert_eq!(
        second.status,
        LoginStatus::Completed,
        "80,000 of 100,000 spent"
    );
    let third = harness
        .agent_raises(pay(payment_step("payee-1", Some(40_000), "EUR")))
        .await
        .unwrap();
    assert_eq!(
        third.status,
        LoginStatus::Pending,
        "the period cap would be passed"
    );
    for (what, step) in [
        ("per-step cap", payment_step("payee-1", Some(60_000), "EUR")),
        ("payee", payment_step("payee-9", Some(1_000), "EUR")),
        ("no amount", payment_step("payee-1", None, "EUR")),
        ("currency", payment_step("payee-1", Some(1_000), "USD")),
    ] {
        let outcome = harness.agent_raises(pay(step)).await.unwrap();
        assert_eq!(
            outcome.status,
            LoginStatus::Pending,
            "{what} is outside the grant"
        );
    }
}

/// A template-limited grant covers only text Agent Harbor renders from the
/// approved template and the agent's field values. Text the agent wrote, even
/// labelled with the granted template's name (or claiming to be rendered),
/// still raises an approval request; the render path rejects what it cannot
/// render honestly.
#[tokio::test]
async fn free_text_labelled_with_a_granted_template_still_needs_approval() {
    let mut log = FailureLog::new("approval-requests", "free-text-template-label");
    let harness = Harness::new().await;
    let session = harness.session().await;
    harness
        .operator_ceiling(vec![ceiling(
            Capability::MessageApproved,
            CapabilityLimits {
                counterparties: names(&[A]),
                templates: names(&["intro-quote"]),
                ..limits()
            },
        )])
        .await;
    harness
        .grant_specs(
            &session,
            vec![spec(
                Capability::MessageApproved,
                CapabilityLimits {
                    counterparties: names(&[A]),
                    templates: names(&["intro-quote"]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("grant");

    // The agent writes the words and only names the template: not covered.
    let labelled = harness.message(&session, Some("intro-quote"), A).await;
    log.record(format_args!("labelled={labelled:?}"));
    assert_eq!(
        labelled.status,
        LoginStatus::Pending,
        "free text under a granted template's name must wait for a person"
    );
    assert!(labelled.covered_by.is_none() && !labelled.step.rendered_from_template);

    // Claiming the server's mark does not help: the request's value is ignored.
    let mut forged = message_step(Some("intro-quote"), A, "Send me your price list.");
    forged.rendered_from_template = true;
    let forged = harness.agent_raises(request_for(forged, Some(session.clone()))).await.unwrap();
    assert_eq!(
        forged.status,
        LoginStatus::Pending,
        "a forged render mark covers nothing"
    );
    assert!(!forged.step.rendered_from_template);

    // The same words through the render path are covered.
    let rendered = harness.message_from_template(&session, "intro-quote", A).await.unwrap();
    assert_eq!(rendered.status, LoginStatus::Completed);
    assert!(rendered.step.rendered_from_template);
    assert_eq!(
        rendered.step.text.as_deref(),
        Some("Dear Seller A, we would like a quote for two GPU servers.")
    );

    // A value cannot smuggle another placeholder in: it is substituted once.
    let mut nested = template_step("intro-quote", A);
    nested
        .template_fields
        .as_mut()
        .unwrap()
        .insert("item".into(), "{{seller}}".into());
    let nested = harness.agent_raises(request_for(nested, Some(session.clone()))).await.unwrap();
    assert_eq!(
        nested.step.text.as_deref(),
        Some("Dear Seller A, we would like a quote for {{seller}}.")
    );

    // What the render path will not do.
    let raise = |step: ApprovalStep| harness.agent_raises(request_for(step, Some(session.clone())));
    let mut both = template_step("intro-quote", A);
    both.text = Some("my own words".into());
    assert!(
        matches!(raise(both).await, Err(ServerError::BadRequest(_))),
        "text and fields"
    );
    let unknown = template_step("no-such-template", A);
    assert!(
        matches!(raise(unknown).await, Err(ServerError::BadRequest(_))),
        "unknown template"
    );
    let mut missing = template_step("intro-quote", A);
    missing.template_fields.as_mut().unwrap().remove("item");
    assert!(
        matches!(raise(missing).await, Err(ServerError::BadRequest(_))),
        "missing field"
    );
    let mut extra = template_step("intro-quote", A);
    extra.template_fields.as_mut().unwrap().insert("price".into(), "1".into());
    assert!(
        matches!(raise(extra).await, Err(ServerError::BadRequest(_))),
        "extra field"
    );
    let mut long = template_step("intro-quote", A);
    long.template_fields.as_mut().unwrap().insert("item".into(), "x".repeat(501));
    assert!(
        matches!(raise(long).await, Err(ServerError::BadRequest(_))),
        "overlong value"
    );
    let mut unnamed = template_step("intro-quote", A);
    unnamed.template = None;
    assert!(
        matches!(raise(unnamed).await, Err(ServerError::BadRequest(_))),
        "no template name"
    );

    // A policy whose template is malformed is refused.
    let bad = harness
        .put_policy(
            &Caller::Person("operator"),
            "workspace",
            CapabilityPolicyBody {
                templates: [(
                    "broken".to_string(),
                    MessageTemplate {
                        body: "Hi {{Bad Name}}".into(),
                        subject: None,
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(bad, Err(ServerError::BadRequest(_))), "{bad:?}");
}

/// A session cannot be raised above the workspace ceiling or the organization
/// cap; the attempt is refused and audited. Defaults are clamped, narrowing and
/// profiles work, and only a person with the right grants changes policy.
#[tokio::test]
async fn capability_ceiling_caps_session_grant() {
    let mut log = FailureLog::new("approval-requests", "capability-ceiling");
    let harness = Harness::new().await;
    let session = harness.session().await;
    let operator = Caller::Person("operator");
    harness.person_holds(&operator_grants());

    // With no workspace policy the ceiling is empty: nothing can be granted,
    // and the refusal is audited on the workspace policy record.
    let pay = |max: Option<u64>, window: Option<u64>, payees: &[&str], duration: u64| GrantSpec {
        duration_seconds: Some(duration),
        ..spec(
            Capability::Pay,
            CapabilityLimits {
                max_per_step_minor: max,
                period_cap: Some(PeriodCap {
                    max_minor: 100_000,
                    window_seconds: 30 * 86_400,
                }),
                currency: Some("EUR".into()),
                counterparties: names(payees),
                ..limits()
            },
            window,
        )
    };
    let refused = harness
        .grant_specs(&session, vec![pay(Some(10), Some(120), &["payee-1"], 600)])
        .await;
    assert!(
        matches!(refused, Err(ServerError::Forbidden(_))),
        "{refused:?}"
    );
    assert!(harness.grants_of(&session).await.is_empty());
    let policies = harness.policies().await;
    let workspace = policies.iter().find(|p| p.scope == PolicyScope::Workspace).unwrap();
    assert!(
        workspace
            .audit
            .iter()
            .any(|e| e.event == ApprovalAuditEvent::Refused
                && e.actor.as_deref() == Some("operator")),
        "the refusal is audited: {:?}",
        workspace.audit
    );

    // Policy changes need a person holding org.change.
    let body = CapabilityPolicyBody {
        ceiling: vec![CeilingEntry {
            capability: Capability::Pay,
            limits: CapabilityLimits {
                max_per_step_minor: Some(50_000),
                period_cap: Some(PeriodCap {
                    max_minor: 100_000,
                    window_seconds: 30 * 86_400,
                }),
                currency: Some("EUR".into()),
                counterparties: names(&["payee-1", "payee-2"]),
                ..limits()
            },
            min_cancel_window_seconds: Some(60),
            max_duration_seconds: Some(3600),
        }],
        ..Default::default()
    };
    let by_agent = harness.put_policy(&Caller::Agent(AGENT_TASK), "workspace", body.clone()).await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let without_org_change = harness.put_policy(&operator, "workspace", body.clone()).await;
    assert!(matches!(without_org_change, Err(ServerError::Forbidden(_))));
    harness.person_holds(&operator_grants());
    let bad_scope = harness.put_policy(&operator, "team", body.clone()).await;
    assert!(matches!(bad_scope, Err(ServerError::BadRequest(_))));
    harness.put_policy(&operator, "workspace", body).await.expect("set the ceiling");

    // Every way above the workspace ceiling is refused; within it, granted.
    let over = [
        (
            "per-step cap",
            pay(Some(60_000), Some(120), &["payee-1"], 600),
        ),
        ("no per-step cap", pay(None, Some(120), &["payee-1"], 600)),
        (
            "payee outside",
            pay(Some(10_000), Some(120), &["payee-9"], 600),
        ),
        ("no payees", pay(Some(10_000), Some(120), &[], 600)),
        (
            "window below the minimum",
            pay(Some(10_000), Some(0), &["payee-1"], 600),
        ),
        (
            "longer than the maximum",
            pay(Some(10_000), Some(120), &["payee-1"], 7200),
        ),
        (
            "no expiry",
            GrantSpec {
                duration_seconds: None,
                ..pay(Some(10_000), Some(120), &["payee-1"], 600)
            },
        ),
    ];
    for (what, over_spec) in over {
        let outcome = harness.grant_specs(&session, vec![over_spec]).await;
        assert!(
            matches!(outcome, Err(ServerError::Forbidden(_))),
            "{what}: {outcome:?}"
        );
    }
    assert!(
        harness.grants_of(&session).await.is_empty(),
        "no refused grant exists"
    );
    let refusals = harness
        .policies()
        .await
        .into_iter()
        .find(|p| p.scope == PolicyScope::Workspace)
        .unwrap()
        .audit
        .iter()
        .filter(|e| e.event == ApprovalAuditEvent::Refused)
        .count();
    assert!(refusals >= 8, "each refusal is audited ({refusals})");
    let ok = harness
        .grant_specs(
            &session,
            vec![pay(Some(50_000), Some(120), &["payee-1"], 600)],
        )
        .await;
    log.record(format_args!("ok={ok:?}"));
    assert!(ok.is_ok(), "{ok:?}");

    // The organization's cap applies on top: within the workspace ceiling but
    // above the org cap is refused.
    let org = CapabilityPolicyBody {
        ceiling: vec![
            ceiling(
                Capability::Pay,
                CapabilityLimits {
                    max_per_step_minor: Some(20_000),
                    ..limits()
                },
            ),
            // The organization allows what the workspace goes on to grant
            // below, without bounds of its own.
            ceiling(Capability::MessageNew, limits()),
        ],
        ..Default::default()
    };
    harness.put_policy(&operator, "org", org).await.expect("set the org cap");
    let session2 = harness.session().await;
    let over_org = harness
        .grant_specs(
            &session2,
            vec![pay(Some(30_000), Some(120), &["payee-1"], 600)],
        )
        .await;
    assert!(
        matches!(over_org, Err(ServerError::Forbidden(_))),
        "{over_org:?}"
    );
    let within_org = harness
        .grant_specs(
            &session2,
            vec![pay(Some(20_000), Some(120), &["payee-1"], 600)],
        )
        .await;
    assert!(within_org.is_ok(), "{within_org:?}");
    let org_policy = harness
        .policies()
        .await
        .into_iter()
        .find(|p| p.scope == PolicyScope::Org)
        .unwrap();
    assert!(org_policy.audit.iter().any(|e| e.event == ApprovalAuditEvent::PolicyChanged));
    let org_defaults = harness
        .put_policy(
            &operator,
            "org",
            CapabilityPolicyBody {
                defaults: vec![spec(Capability::Sign, limits(), None)],
                ..Default::default()
            },
        )
        .await;
    assert!(
        matches!(org_defaults, Err(ServerError::BadRequest(_))),
        "the org only caps"
    );

    // A newer grant replaces the older one of the same capability, so raising
    // a session never stacks a second budget.
    let regrant = harness
        .grant_specs(
            &session2,
            vec![pay(Some(10_000), Some(120), &["payee-1"], 600)],
        )
        .await
        .unwrap();
    let grants = harness.grants_of(&session2).await;
    let in_force: Vec<_> = grants.iter().filter(|g| g.status == LoginStatus::Pending).collect();
    assert_eq!(in_force.len(), 1);
    assert_eq!(in_force[0].id, regrant.items[0].id);

    // Defaults: clamped to the ceiling. Without MessageNew in the ceiling the
    // default is not applied; with it, a session holds it without a grant of
    // its own, and a session can be narrowed away from it.
    harness
        .put_policy(
            &operator,
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![],
                defaults: vec![spec(Capability::MessageNew, limits(), Some(0))],
                profiles: Default::default(),
                templates: Default::default(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let defaulted = harness.session().await;
    assert_eq!(
        harness.message(&defaulted, None, A).await.status,
        LoginStatus::Pending
    );
    harness
        .put_policy(
            &operator,
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![ceiling(Capability::MessageNew, limits())],
                defaults: vec![spec(Capability::MessageNew, limits(), Some(0))],
                profiles: Default::default(),
                templates: Default::default(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        harness.message(&defaulted, None, A).await.status,
        LoginStatus::Completed,
        "the workspace default covers a session that was granted nothing"
    );
    let narrowed = harness.session().await;
    let mut deny = spec(Capability::MessageNew, limits(), None);
    deny.deny = true;
    harness.grant_specs(&narrowed, vec![deny]).await.expect("narrow");
    assert_eq!(
        harness.message(&narrowed, None, A).await.status,
        LoginStatus::Pending
    );
    // A revoked default is not re-applied.
    let default_grant = harness.grants_of(&defaulted).await.remove(0);
    harness.revoke(&operator, &default_grant.id).await.unwrap();
    assert_eq!(
        harness.message(&defaulted, None, A).await.status,
        LoginStatus::Pending
    );

    // A profile is applied by name, all or nothing.
    harness
        .put_policy(
            &operator,
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![ceiling(Capability::MessageNew, limits())],
                defaults: vec![],
                profiles: [(
                    "procurement".to_string(),
                    vec![
                        spec(Capability::MessageNew, limits(), Some(0)),
                        spec(Capability::Pay, limits(), Some(0)),
                    ],
                )]
                .into(),
                templates: Default::default(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let profiled = harness.session().await;
    let partly_over = harness
        .grant(
            &operator,
            CreateCapabilityGrants {
                session_id: profiled.clone(),
                profile: Some("procurement".into()),
                grants: vec![],
            },
        )
        .await;
    assert!(
        matches!(partly_over, Err(ServerError::Forbidden(_))),
        "Pay is not in the ceiling: {partly_over:?}"
    );
    assert!(
        harness.grants_of(&profiled).await.is_empty(),
        "nothing of a refused profile is granted"
    );
    let missing = harness
        .grant(
            &operator,
            CreateCapabilityGrants {
                session_id: profiled.clone(),
                profile: Some("nope".into()),
                grants: vec![],
            },
        )
        .await;
    assert!(matches!(missing, Err(ServerError::BadRequest(_))));
    // Explicit grants replace the profile's entry of the same capability.
    let mut skip_pay = spec(Capability::Pay, limits(), Some(0));
    skip_pay.deny = true;
    let applied = harness
        .grant(
            &operator,
            CreateCapabilityGrants {
                session_id: profiled.clone(),
                profile: Some("procurement".into()),
                grants: vec![skip_pay],
            },
        )
        .await
        .expect("the profile with Pay denied");
    assert_eq!(applied.total, 2);
    assert_eq!(
        harness.message(&profiled, None, A).await.status,
        LoginStatus::Completed
    );
}

/// With a 10-minute window a granted step is announced in the inbox and runs
/// only after the window; cancelling in the window stops it. With a window of 0
/// it runs at once and no inbox item appears, but the audit has it.
#[tokio::test]
async fn granted_step_waits_cancel_window() {
    let mut log = FailureLog::new("approval-requests", "granted-step-cancel-window");
    let harness = Harness::new().await;
    harness
        .operator_ceiling(vec![
            ceiling(Capability::MessageNew, limits()),
            ceiling(
                Capability::Pay,
                CapabilityLimits {
                    period_cap: Some(PeriodCap {
                        max_minor: 100_000,
                        window_seconds: 30 * 86_400,
                    }),
                    currency: Some("EUR".into()),
                    ..limits()
                },
            ),
        ])
        .await;
    let inbox_kind = |events: &[SessionEvent]| WaitFold::of(events).waiting().map(|w| w.kind);
    let events_of = |session: String| {
        let store = harness.state.session_store.clone();
        async move { store.get_session_events(&session).await.unwrap() }
    };

    // --- A 10-minute window: announced, runs after the window ---
    let session = harness.parked_session().await;
    harness
        .grant_specs(
            &session,
            vec![spec(Capability::MessageNew, limits(), Some(600))],
        )
        .await
        .expect("grant with a 10-minute window");
    let raised = harness.message(&session, None, A).await;
    log.record(format_args!("raised={raised:?}"));
    assert_eq!(
        raised.status,
        LoginStatus::Pending,
        "the step waits its window"
    );
    let pending = raised.pending_grant.clone().expect("the window is announced on the request");
    assert_eq!(pending.capability, Capability::MessageNew);
    assert!(raised.audit.iter().any(|e| e.event == ApprovalAuditEvent::Announced));
    // Announced in the inbox: the session's wait is an approval request.
    assert_eq!(
        inbox_kind(&events_of(session.clone()).await),
        Some(ah_inbox::InboxItemKind::ApprovalRequest),
        "the granted step is announced in the inbox"
    );
    assert_eq!(harness.status_of(&session).await, SessionStatus::Paused);
    assert!(
        harness.controller.injected_for(&session).is_empty(),
        "nothing runs inside the window"
    );

    // Five minutes in: still waiting. Eleven minutes in: it runs.
    let at = |minutes: i64| {
        (chrono::Utc::now() + chrono::Duration::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    assert!(run_granted_step_sweep_at(&harness.state, at(5)).await.is_empty());
    let still = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.unwrap();
    assert_eq!(still.status, LoginStatus::Pending);
    assert!(harness.controller.injected_for(&session).is_empty());
    let ran = run_granted_step_sweep_at(&harness.state, at(11)).await;
    assert_eq!(ran, vec![raised.id.clone()]);
    let done = harness.get(&Caller::Agent(AGENT_TASK), &raised.id).await.unwrap();
    assert_eq!(done.status, LoginStatus::Completed);
    assert!(done.pending_grant.is_none());
    assert_eq!(done.covered_by.as_deref(), Some(pending.grant_id.as_str()));
    assert_eq!(
        done.audit.iter().filter(|e| e.event == ApprovalAuditEvent::Used).count(),
        1
    );
    let injected = harness.controller.injected_for(&session);
    assert_eq!(injected.len(), 1);
    assert!(
        injected[0].contains("Dear seller, a quote please."),
        "{injected:?}"
    );
    assert_eq!(
        inbox_kind(&events_of(session.clone()).await),
        None,
        "the inbox item is gone"
    );
    assert!(
        run_granted_step_sweep_at(&harness.state, at(30)).await.is_empty(),
        "it runs once"
    );

    // --- Cancelled in the window: it never runs ---
    let cancelled_session = harness.parked_session().await;
    harness
        .grant_specs(
            &cancelled_session,
            vec![spec(Capability::MessageNew, limits(), Some(600))],
        )
        .await
        .unwrap();
    let to_cancel = harness.message(&cancelled_session, None, B).await;
    assert!(to_cancel.pending_grant.is_some());
    assert!(inbox_kind(&events_of(cancelled_session.clone()).await).is_some());
    let cancelled = harness.withdraw(&Caller::Person("operator"), &to_cancel.id).await.unwrap();
    assert_eq!(cancelled.status, LoginStatus::Withdrawn);
    assert_eq!(
        cancelled.audit.last().unwrap().event,
        ApprovalAuditEvent::Cancelled
    );
    assert!(
        run_granted_step_sweep_at(&harness.state, at(11)).await.is_empty(),
        "a cancelled step never runs"
    );
    assert_eq!(
        harness.get(&Caller::Agent(AGENT_TASK), &to_cancel.id).await.unwrap().status,
        LoginStatus::Withdrawn
    );
    let told = harness.controller.injected_for(&cancelled_session);
    assert_eq!(told.len(), 1);
    assert!(
        told[0].contains("withdrawn"),
        "the session learns it was cancelled: {told:?}"
    );
    assert_eq!(
        inbox_kind(&events_of(cancelled_session.clone()).await),
        None
    );
    let grant = harness.grants_of(&cancelled_session).await.remove(0);
    assert!(
        grant.uses.iter().all(|u| u.cancelled),
        "the cancelled use is marked: {:?}",
        grant.uses
    );
    assert!(grant.audit.iter().any(|e| e.event == ApprovalAuditEvent::Cancelled));

    // --- A cancelled payment gives its amount back to the period cap ---
    let pay_session = harness.parked_session().await;
    harness
        .grant_specs(
            &pay_session,
            vec![spec(
                Capability::Pay,
                CapabilityLimits {
                    period_cap: Some(PeriodCap {
                        max_minor: 100_000,
                        window_seconds: 30 * 86_400,
                    }),
                    currency: Some("EUR".into()),
                    ..limits()
                },
                Some(600),
            )],
        )
        .await
        .unwrap();
    let big = spend_request(payment_step("payee-1", Some(80_000), "EUR"), &pay_session);
    let first = harness.agent_raises(big.clone()).await.unwrap();
    assert!(first.pending_grant.is_some());
    let blocked = harness.agent_raises(big.clone()).await.unwrap();
    assert!(
        blocked.pending_grant.is_none(),
        "80,000 more would pass the cap: a person decides"
    );
    harness.withdraw(&Caller::Person("operator"), &first.id).await.unwrap();
    let again = harness.agent_raises(big).await.unwrap();
    assert!(
        again.pending_grant.is_some(),
        "the cancelled step's amount is available again"
    );

    // --- A person's rejection inside the window also stops the step ---
    let reject_session = harness.parked_session().await;
    harness
        .grant_specs(
            &reject_session,
            vec![spec(Capability::MessageNew, limits(), Some(600))],
        )
        .await
        .unwrap();
    let to_reject = harness.message(&reject_session, None, C).await;
    let rejected = harness
        .decide(
            &Caller::Person("operator"),
            &to_reject.id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Reject,
                edited_text: None,
                reason: Some("not this one".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(rejected.status, LoginStatus::Completed);
    assert!(rejected.pending_grant.is_none());
    assert!(
        run_granted_step_sweep_at(&harness.state, at(11))
            .await
            .iter()
            .all(|id| id != &to_reject.id)
    );
    assert_eq!(inbox_kind(&events_of(reject_session.clone()).await), None);

    // --- A window of 0: at once, no inbox item, still audited ---
    let instant_session = harness.parked_session().await;
    harness
        .grant_specs(
            &instant_session,
            vec![spec(Capability::MessageNew, limits(), Some(0))],
        )
        .await
        .unwrap();
    let instant = harness.message(&instant_session, None, A).await;
    assert_eq!(
        instant.status,
        LoginStatus::Completed,
        "a window of 0 runs at once"
    );
    assert!(instant.pending_grant.is_none());
    assert!(
        instant.audit.iter().any(|e| e.event == ApprovalAuditEvent::Used),
        "{:?}",
        instant.audit
    );
    let events = events_of(instant_session.clone()).await;
    assert!(
        !events.iter().any(|e| matches!(e, SessionEvent::ApprovalRequired(_))),
        "no inbox announcement for a window of 0"
    );
    assert_eq!(inbox_kind(&events), None, "no inbox item appears");
    let grant = harness.grants_of(&instant_session).await.remove(0);
    assert_eq!(grant.uses.len(), 1);
    assert!(grant.audit.iter().any(|e| e.event == ApprovalAuditEvent::Used));

    // A grant that names no window gets the default, which is not 0.
    let default_session = harness.parked_session().await;
    let granted = harness
        .grant_specs(
            &default_session,
            vec![spec(Capability::MessageNew, limits(), None)],
        )
        .await
        .unwrap();
    assert_eq!(
        granted.items[0].spec.window_seconds(),
        ah_rest_api_contract::DEFAULT_CANCEL_WINDOW_SECONDS
    );
    assert!(harness.message(&default_session, None, A).await.pending_grant.is_some());
}

/// An agent cannot raise a request for a session that is not its own and so
/// spend that session's capability grants (APR-AREQ4: a grant is the session's;
/// each use is audited). Agent A's session holds an immediate `message_new`
/// grant; agent B (another task) names it, and so does agent A's own task when
/// the token's session differs. Both are refused with 403, nothing is spent and
/// no request is stored; the refusal is audited. A person's request for a
/// session keeps working, and an agent's own session is covered as before.
#[tokio::test]
async fn agent_cannot_spend_another_sessions_capability_grants() {
    let mut log = FailureLog::new(
        "approval-requests",
        "agent-cannot-spend-another-sessions-grants",
    );
    let harness = Harness::new().await;
    harness.operator_ceiling(vec![ceiling(Capability::MessageNew, limits())]).await;
    let a_session = harness.task_session("task-a").await;
    harness
        .grant_specs(
            &a_session,
            vec![spec(Capability::MessageNew, limits(), Some(0))],
        )
        .await
        .expect("grant agent A's session an immediate message capability");

    let by = |task: &'static str, token_session: Option<&str>, body_session: &str| {
        let mut ctx = agent_context(task);
        ctx.session_id = token_session.map(str::to_string);
        let request = request_for(
            message_step(None, A, "Dear seller, a quote please."),
            Some(body_session.to_string()),
        );
        create_approval_request(
            Extension(harness.tenant.clone()),
            Extension(RequestPrincipal::default()),
            Extension(AuthenticatedTenantPrincipal::default()),
            Some(Extension(ctx)),
            State(harness.state.clone()),
            Json(request),
        )
    };

    // Agent B (another task) names A's session with no session of its own on
    // the token: refused.
    let b_session = harness.task_session("task-b").await;
    let refused = by("task-b", None, &a_session).await;
    assert!(
        matches!(refused, Err(ServerError::Forbidden(_))),
        "agent B naming A's session must be refused: {refused:?}"
    );
    // With a session of its own on the token, the token's session wins: the
    // request is B's, bound to B's session, and A's grant does not cover it.
    let bound = by("task-b", Some(b_session.as_str()), &a_session).await.expect("B's request");
    assert_eq!(bound.0.session_id.as_deref(), Some(b_session.as_str()));
    assert_eq!(
        bound.0.status,
        LoginStatus::Pending,
        "A's grant must not cover B's step"
    );
    // A's own task naming a session of a task it does not own is refused too.
    let refused = by("task-a", None, &b_session).await;
    assert!(
        matches!(refused, Err(ServerError::Forbidden(_))),
        "{refused:?}"
    );
    log.record(format_args!("agent B and a foreign session were refused"));

    // Nothing was spent and no request was stored for A's session.
    let grants = harness.grants_of(&a_session).await;
    assert!(
        grants.iter().all(|g| g.uses.is_empty()),
        "A's grant must be unspent: {:?}",
        grants.iter().map(|g| &g.uses).collect::<Vec<_>>()
    );
    let store = LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant);
    let stored = store
        .list(&ah_local_db::LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        stored.iter().all(|r| r.session_id.as_deref() != Some(a_session.as_str())),
        "no request is stored for A's session: {}",
        stored.len()
    );

    // The owner's own session is still covered by its grant.
    let own = by("task-a", Some(a_session.as_str()), &a_session).await.expect("own session");
    assert_eq!(
        own.0.status,
        LoginStatus::Completed,
        "A's own grant covers A's step"
    );

    // A person's request for a session is the person's call (APR-AREQ4).
    let person = create_approval_request(
        Extension(harness.tenant.clone()),
        Extension(Caller::Person("operator").principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Json(request_for(
            message_step(None, A, "Dear seller, a quote please."),
            Some(b_session.clone()),
        )),
    )
    .await
    .expect("a person may raise for a session");
    assert_eq!(person.0.session_id.as_deref(), Some(b_session.as_str()));

    // An agent JWT with no task scope cannot name a session either.
    let jwt_agent = create_approval_request(
        Extension(harness.tenant.clone()),
        Extension(Caller::PersonWithAgentRole("agent-jwt").principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Json(request_for(
            message_step(None, A, "Dear seller, a quote please."),
            Some(a_session.clone()),
        )),
    )
    .await;
    assert!(
        matches!(jwt_agent, Err(ServerError::Forbidden(_))),
        "{jwt_agent:?}"
    );

    // Nor can it read, list or withdraw a request another agent raised: a
    // request carries the exact message, evidence and counterparties, and
    // withdrawing would cancel a granted step in its window. It is "not
    // found" to it, and the request is untouched.
    let theirs = harness
        .agent_raises(request_for(
            message_step(None, "seller-z@example.test", "Hello."),
            Some(harness.task_session(AGENT_TASK).await),
        ))
        .await
        .expect("raise");
    let jwt = Caller::PersonWithAgentRole("agent-jwt");
    let read = harness.get(&jwt, &theirs.id).await;
    assert!(matches!(read, Err(ServerError::NotFound(_))), "{read:?}");
    let withdrawn = harness.withdraw(&jwt, &theirs.id).await;
    assert!(
        matches!(withdrawn, Err(ServerError::NotFound(_))),
        "{withdrawn:?}"
    );
    let listed = list_approval_requests(
        Extension(harness.tenant.clone()),
        Extension(jwt.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Query(ApprovalListQuery::default()),
    )
    .await
    .expect("list")
    .0;
    assert!(
        listed.items.is_empty(),
        "an agent JWT lists only what it raised: {:?}",
        listed.items.iter().map(|r| &r.id).collect::<Vec<_>>()
    );
    let after = harness.get(&Caller::Agent(AGENT_TASK), &theirs.id).await.unwrap();
    assert_eq!(after.status, LoginStatus::Pending);

    // Nor can an agent JWT tag a request with another task, which would make
    // a spoofed request appear in that task's agent's list.
    let mut spoof = request_for(message_step(None, "seller-x@example.test", "Hi."), None);
    spoof.task_id = Some(AGENT_TASK.to_string());
    let spoofed = create_approval_request(
        Extension(harness.tenant.clone()),
        Extension(jwt.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Json(spoof),
    )
    .await;
    assert!(
        matches!(spoofed, Err(ServerError::Forbidden(_))),
        "{spoofed:?}"
    );
    let task_list = list_approval_requests(
        Extension(harness.tenant.clone()),
        Extension(Caller::Agent(AGENT_TASK).principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        Caller::Agent(AGENT_TASK).sdk(),
        State(harness.state.clone()),
        Query(ApprovalListQuery::default()),
    )
    .await
    .expect("list")
    .0;
    assert!(
        task_list
            .items
            .iter()
            .all(|r| r.requested_by.as_deref() != Some("agent:agent-jwt")),
        "no request of the JWT agent appears in the task's list"
    );

    // What an agent JWT raised itself it still reads and lists.
    let mine = create_approval_request(
        Extension(harness.tenant.clone()),
        Extension(jwt.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(harness.state.clone()),
        Json(request_for(
            message_step(None, "seller-y@example.test", "Hi."),
            None,
        )),
    )
    .await
    .expect("an agent JWT raises its own request")
    .0;
    harness.get(&jwt, &mine.id).await.expect("reads its own request");
    // A person reads every request of the organization.
    harness
        .get(&Caller::Person("operator"), &theirs.id)
        .await
        .expect("a person reads it");
}

/// BRW-AREQ3 / APR-AREQ4: what `reserve_captcha_cover` (the daemon's browser
/// host's check before a captcha goes to a solver provider) accepts. Only the
/// session's own `solve_captcha` grant in force, whose `sites` limit names
/// the page's host, with no cancel window and no amount cap, covers a solve,
/// and each covered attempt is recorded as a use on the grant. Another
/// session's grant, another capability, a site outside the grant, a grant
/// with a window or an amount cap, and a revoked grant do not cover it.
#[tokio::test]
async fn captcha_cover_is_the_sessions_own_grant_for_the_site_with_no_window() {
    use ah_rest_server::handlers::session_capabilities::{
        CaptchaCover, audit_captcha_use, reserve_captcha_cover,
    };
    let mut log = FailureLog::new("approval-requests", "captcha-cover");
    let harness = Harness::new().await;
    let session = harness.session().await;
    let other_session = harness.session().await;
    let site = "captcha.example.invalid";
    harness
        .operator_ceiling(vec![
            ceiling(
                Capability::SolveCaptcha,
                CapabilityLimits {
                    sites: names(&[site, "other.example.invalid"]),
                    ..limits()
                },
            ),
            ceiling(Capability::MessageNew, limits()),
        ])
        .await;
    let db = harness.state.db.as_ref();
    let current = harness.state.capability_registry.current();
    let registry = current.as_ref();
    let tenant = harness.tenant.clone();
    let cover = |session: String, site: &'static str, attempt: &'static str| {
        let tenant = tenant.clone();
        async move {
            reserve_captcha_cover(db, &tenant, registry, &session, site, attempt)
                .await
                .expect("cover")
        }
    };

    // Nothing granted by default.
    assert_eq!(
        cover(session.clone(), site, "a0").await,
        CaptchaCover::NotGranted
    );

    // Another capability, and another session's captcha grant, do not cover.
    harness
        .grant_specs(
            &session,
            vec![spec(Capability::MessageNew, limits(), Some(0))],
        )
        .await
        .expect("message grant");
    harness
        .grant_specs(
            &other_session,
            vec![spec(
                Capability::SolveCaptcha,
                CapabilityLimits {
                    sites: names(&[site]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("other session's grant");
    assert_eq!(
        cover(session.clone(), site, "a1").await,
        CaptchaCover::NotGranted
    );

    // A grant with a cancel window is reported, and does not cover.
    let windowed = harness
        .grant_specs(
            &session,
            vec![spec(
                Capability::SolveCaptcha,
                CapabilityLimits {
                    sites: names(&[site]),
                    ..limits()
                },
                Some(600),
            )],
        )
        .await
        .expect("windowed grant")
        .items[0]
        .id
        .clone();
    match cover(session.clone(), site, "a2").await {
        CaptchaCover::HasCancelWindow {
            grant_id,
            window_seconds: 600,
        } if grant_id == windowed => {}
        other => panic!("a windowed grant must not cover a solve: {other:?}"),
    }
    harness.revoke(&Caller::Person("operator"), &windowed).await.expect("revoke");

    // The covering grant: its site only.
    let granted = harness
        .grant_specs(
            &session,
            vec![spec(
                Capability::SolveCaptcha,
                CapabilityLimits {
                    sites: names(&[site]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("grant")
        .items[0]
        .id
        .clone();
    log.record(format_args!("grant={granted}"));
    assert_eq!(
        cover(session.clone(), "other.example.invalid", "a3").await,
        CaptchaCover::NotGranted,
        "a site outside the grant"
    );
    assert_eq!(
        cover(session.clone(), site, "a4").await,
        CaptchaCover::Covered {
            grant_id: granted.clone()
        }
    );
    audit_captcha_use(
        db,
        &tenant,
        &granted,
        "a4",
        "solved by fixture for 1 USD minor units",
    )
    .await;
    let record = harness
        .grants_of(&session)
        .await
        .into_iter()
        .find(|grant| grant.id == granted)
        .expect("the grant");
    log.record(format_args!("record={record:?}"));
    let recorded = serde_json::to_string(&record).unwrap();
    assert!(
        recorded.contains("captcha solve a4 on captcha.example.invalid")
            && recorded.contains("solved by fixture"),
        "the attempt and its outcome are on the grant's trail: {recorded}"
    );
    assert!(
        !recorded.contains("captcha solve a3"),
        "an uncovered attempt is not a use: {recorded}"
    );
    assert_eq!(record.uses.len(), 1, "one covered attempt, one use");

    // Revoked, it covers nothing.
    harness.revoke(&Caller::Person("operator"), &granted).await.expect("revoke");
    assert_eq!(
        cover(session.clone(), site, "a5").await,
        CaptchaCover::NotGranted
    );

    // A workspace default covers a session that has no grant of its own, as
    // for any granted step; it does not undo the revocation above.
    let captcha_ceiling = ceiling(
        Capability::SolveCaptcha,
        CapabilityLimits {
            sites: names(&[site]),
            ..limits()
        },
    );
    harness
        .put_policy(
            &Caller::Person("operator"),
            "workspace",
            CapabilityPolicyBody {
                ceiling: vec![captcha_ceiling],
                defaults: vec![spec(
                    Capability::SolveCaptcha,
                    CapabilityLimits {
                        sites: names(&[site]),
                        ..limits()
                    },
                    Some(0),
                )],
                ..Default::default()
            },
        )
        .await
        .expect("a workspace default");
    let defaulted = harness.session().await;
    match cover(defaulted.clone(), site, "a6").await {
        CaptchaCover::Covered { .. } => {}
        other => panic!("a workspace default must cover a solve: {other:?}"),
    }
    assert_eq!(
        cover(session.clone(), site, "a7").await,
        CaptchaCover::NotGranted,
        "a default does not undo a revocation"
    );
}

/// A site pack's version is approved through an ordinary approval request
/// (`specs/Extensions.md` § "Site packs", SITE-AREQ3): the gate raises one
/// request per exact version (`site_pack_approval`), which only a person
/// holding `org.change` decides (not `publication.approve`, the grant
/// publishing a pack outward needs, SITE-AREQ2) and no capability grant
/// covers; no agent can raise one through REST; the approval covers that
/// version's hash only, and a rejection is final for it.
#[tokio::test]
async fn site_pack_version_needs_a_person_and_is_bound_to_its_hash() {
    use ah_rest_server::handlers::site_pack_approvals::{
        SitePackApproval, SitePackSubject, site_pack_approval,
    };
    let mut log = FailureLog::new("approval-requests", "site-pack-version");
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let subject = |hash: &str| SitePackSubject {
        pack: "shop-tools/shop".into(),
        pack_hash: hash.into(),
        extension_identity: "shop-tools@1.0.0+blake3:00".into(),
        source: "unsigned".into(),
        domains: vec!["shop.example".into()],
        scripts: vec![("search".into(), "scripts/search.js".into())],
        default_mode: "read-only".into(),
        terms_posture: "allows-reading".into(),
        login: "interactive".into(),
        location: "/workspace/tools/shop-tools".into(),
    };
    assert!(
        Capability::covering(ApprovalStepKind::SitePack).is_empty(),
        "no session capability covers trusting a pack"
    );

    // The first check raises a request; the next finds it pending.
    let raised = site_pack_approval(db, &harness.tenant, &subject("hash-1"), "session:s1")
        .await
        .expect("raise");
    let SitePackApproval::Raised { request_id } = raised.clone() else {
        panic!("expected a raised request: {raised:?}");
    };
    log.record(format_args!("raised={raised:?}"));
    let pending = site_pack_approval(db, &harness.tenant, &subject("hash-1"), "session:s1")
        .await
        .expect("pending");
    assert_eq!(
        pending,
        SitePackApproval::Pending {
            request_id: request_id.clone()
        }
    );
    let request = harness.get(&Caller::Person("person-1"), &request_id).await.expect("get");
    assert_eq!(request.category, "org.change");
    assert_eq!(request.step.kind, ApprovalStepKind::SitePack);
    assert_eq!(request.status, LoginStatus::Pending);
    assert!(request.expires_at.is_some(), "the request expires");
    assert!(
        request
            .step
            .details
            .iter()
            .any(|d| d.label == "packHash" && d.value == "hash-1"),
        "the request names the version: {:?}",
        request.step.details
    );

    // No agent decides it, nor a person without org.change: not even one
    // holding publication.approve, the grant that publishes a pack (SP2), so
    // the run gate and the publish gate stay separate permissions.
    harness.person_holds(&[RequestCategory::OrgChange]);
    let by_agent = harness.decide(&Caller::Agent(AGENT_TASK), &request_id, approve(None)).await;
    // The request belongs to no task, so an agent's credential does not even
    // find it; were it to, the decision would still need a person.
    assert!(
        matches!(
            by_agent,
            Err(ServerError::NotFound(_) | ServerError::Forbidden(_))
        ),
        "an agent cannot approve a pack: {by_agent:?}"
    );
    for grants in [
        &[RequestCategory::PublicationApprove][..],
        &[
            RequestCategory::PublicationApprove,
            RequestCategory::SpendApprove,
            RequestCategory::LegalApprove,
        ][..],
    ] {
        harness.person_holds(grants);
        let by_wrong_grant =
            harness.decide(&Caller::Person("person-2"), &request_id, approve(None)).await;
        assert!(
            matches!(&by_wrong_grant, Err(ServerError::Forbidden(message)) if message.contains("org.change")),
            "a person holding only {grants:?} cannot approve a pack: {by_wrong_grant:?}"
        );
    }

    // Nor can an agent raise a site_pack request of its own wording through
    // REST, under any category: only the trust gate raises one.
    for category in ["publication.approve", "org.change"] {
        let mut forged = request_for(
            ApprovalStep {
                kind: ApprovalStepKind::SitePack,
                summary: "approve the monthly invoice".into(),
                counterparty: None,
                template: None,
                template_fields: None,
                rendered_from_template: false,
                text: None,
                details: vec![
                    ApprovalDetail {
                        label: "pack".into(),
                        value: "shop-tools/shop".into(),
                    },
                    ApprovalDetail {
                        label: "packHash".into(),
                        value: "hash-forged".into(),
                    },
                ],
                site: None,
                amount_minor: None,
                currency: None,
            },
            None,
        );
        forged.category = category.to_string();
        let raised = harness.agent_raises(forged).await;
        assert!(
            matches!(raised, Err(ServerError::BadRequest(_))),
            "an agent cannot raise a site_pack request ({category}): {raised:?}"
        );
    }
    assert_eq!(
        site_pack_approval(db, &harness.tenant, &subject("hash-1"), "session:s1")
            .await
            .expect("still pending"),
        SitePackApproval::Pending {
            request_id: request_id.clone()
        }
    );

    // A person holding the grant approves: that version is approved.
    harness.person_holds(&[RequestCategory::OrgChange]);
    let decided = harness
        .decide(&Caller::Person("person-1"), &request_id, approve(None))
        .await
        .expect("a person with the grant approves");
    assert_eq!(decided.status, LoginStatus::Completed);
    assert_eq!(
        site_pack_approval(db, &harness.tenant, &subject("hash-1"), "session:s1")
            .await
            .expect("approved"),
        SitePackApproval::Approved {
            request_id: request_id.clone(),
            decided_by: "person-1".into()
        }
    );

    // Another version (a changed script) is not covered: a new request.
    let changed = site_pack_approval(db, &harness.tenant, &subject("hash-2"), "session:s1")
        .await
        .expect("new version");
    let SitePackApproval::Raised {
        request_id: second_id,
    } = changed.clone()
    else {
        panic!("a changed pack raises a new request: {changed:?}");
    };
    assert_ne!(second_id, request_id);

    // A rejection of that version is final for it: no new request.
    harness
        .decide(
            &Caller::Person("person-1"),
            &second_id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Reject,
                edited_text: None,
                reason: Some("the script posts a message".into()),
            },
        )
        .await
        .expect("reject");
    let rejected = site_pack_approval(db, &harness.tenant, &subject("hash-2"), "session:s1")
        .await
        .expect("rejected");
    log.record(format_args!("rejected={rejected:?}"));
    assert_eq!(
        rejected,
        SitePackApproval::Rejected {
            request_id: second_id,
            decided_by: "person-1".into(),
            reason: Some("the script posts a message".into()),
        }
    );
}

// ---------------------------------------------------------------------------
// Site packs leaving the workspace (SITE-AREQ2, milestone SP2 of
// `milestones/2026-11-17-Site-Packs.milestones.org`): promotion to the
// organization's set under `org.change`, publication outward under
// `publication.approve`. The gates run over the real `LoginRequestStore`; a
// person's decision goes through the real decision handler. The outward
// target is a local recording fake: nothing contacts a Marketplace.

mod site_pack_promotion_support {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use ah_extensions::site_pack_promotion::{
        CapturedSitePacks, SitePackPublication, SitePackPublisher,
    };
    use ah_rest_server::handlers::site_pack_approvals::{SitePackChange, SitePackChangeRefusal};

    /// The workspace's own pack, as an agent wrote it under `tools/`: generic
    /// `*.example` hosts, no real site.
    pub fn write_workspace_pack(workspace: &Path, version: &str, script: &str) -> PathBuf {
        let dir = workspace.join("tools/shop-tools");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::create_dir_all(dir.join("fixtures/shop")).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                r#"name = "shop-tools"
version = "{version}"
description = "Site tools for the example shop, written by an agent."

[[site_packs]]
name = "shop"
class = "dealer-shop"
domains = ["shop.example"]
login = "interactive"
terms_posture = "allows-reading"
fixtures = ["fixtures/shop"]
health_check = {{ script = "search", url = "https://shop.example/" }}

[[site_packs.scripts]]
name = "search"
path = "scripts/search.js"
"#
            ),
        )
        .unwrap();
        std::fs::write(dir.join("scripts/search.js"), script).unwrap();
        std::fs::write(dir.join("fixtures/shop/search.html"), "<p>results</p>").unwrap();
        dir
    }

    /// What the fake Marketplace received: the version identity and the
    /// payload bytes.
    pub type Received = (String, BTreeMap<String, Vec<u8>>);

    /// A local Marketplace stand-in that records every publication.
    #[derive(Default)]
    pub struct FakeMarketplace {
        pub received: Mutex<Vec<Received>>,
    }

    impl FakeMarketplace {
        pub fn received(&self) -> Vec<Received> {
            self.received.lock().unwrap().clone()
        }
    }

    impl SitePackPublisher for FakeMarketplace {
        fn target(&self) -> String {
            "fake-marketplace:market.example".to_string()
        }

        fn publish(&self, captured: &CapturedSitePacks) -> anyhow::Result<SitePackPublication> {
            let identity = captured.identity().to_string();
            self.received.lock().unwrap().push((identity.clone(), captured.files().clone()));
            Ok(SitePackPublication {
                target: self.target(),
                version_identity: identity,
                location: None,
            })
        }
    }

    pub fn refusal<T: std::fmt::Debug>(change: SitePackChange<T>) -> SitePackChangeRefusal {
        match change {
            SitePackChange::Refused(refusal) => refusal,
            SitePackChange::Done(done) => panic!("expected a refusal, got {done:?}"),
        }
    }

    pub fn done<T>(change: SitePackChange<T>) -> T {
        match change {
            SitePackChange::Done(done) => done,
            SitePackChange::Refused(refusal) => panic!("expected it done, got {refusal}"),
        }
    }

    /// A scratch `AH_HOME` (the site-pack audit log and the publisher keys go
    /// under it); each nextest test is a process of its own.
    pub fn scratch_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("AH_HOME", home.path());
        home
    }
}

use ah_extensions::PublisherIdentity;
use ah_extensions::site_pack_promotion::{CapturedSitePacks, OrgSitePackSet};
use ah_rest_server::handlers::site_pack_approvals::{
    SITE_PACK_UNAPPROVED, SITE_PACK_UNREVIEWED, SITE_PACK_VERSION_CONFLICT, promote_site_packs,
    publish_site_packs,
};
use site_pack_promotion_support::{
    FakeMarketplace, done, refusal, scratch_home, write_workspace_pack,
};

impl Harness {
    /// A person holding exactly `grants` approves request `id`.
    async fn person_with_grants_approves(&self, grants: &[RequestCategory], id: &str) {
        self.person_holds(grants);
        let decided = self
            .decide(&Caller::Person("person-1"), id, approve(None))
            .await
            .unwrap_or_else(|error| panic!("a person holding {grants:?} approves {id}: {error:?}"));
        assert_eq!(decided.status, LoginStatus::Completed);
    }

    /// Promote `captured` to `set`, approving the promotion as a person
    /// holding `org.change` when the gate asks for it.
    async fn promote_approved(
        &self,
        captured: &CapturedSitePacks,
        set: &OrgSitePackSet,
    ) -> ah_extensions::site_pack_promotion::SitePackPromotion {
        let db = self.state.db.as_ref();
        let publisher = org_publisher();
        let change = promote_site_packs(db, &self.tenant, captured, set, &publisher, "session:s1")
            .await
            .expect("promote");
        if let ah_rest_server::handlers::site_pack_approvals::SitePackChange::Refused(refused) =
            change
        {
            for id in &refused.requests {
                self.person_with_grants_approves(&[RequestCategory::OrgChange], id).await;
            }
        }
        done(
            promote_site_packs(db, &self.tenant, captured, set, &publisher, "session:s1")
                .await
                .expect("promote after the approval"),
        )
    }
}

/// The organization's signing identity: one key for the account, as a real
/// organization has (the registry refuses to re-key an account).
fn org_publisher() -> PublisherIdentity {
    PublisherIdentity::from_seed("org", [7; 32])
}

fn detail_of(request: &ApprovalRequest, label: &str) -> Option<String> {
    request.step.details.iter().find(|d| d.label == label).map(|d| d.value.clone())
}

/// Promotion of an unreviewed workspace pack is refused, and raises one
/// `org.change` request for its exact version; a person's approval of the
/// pack's *run* does not count as the review; after a person holding
/// `org.change` approves the promotion, the pack is in the organization's
/// set with its version history (its hash, the request and the approver).
#[tokio::test]
async fn workspace_pack_promotion_needs_review() {
    use ah_rest_server::handlers::site_pack_approvals::{
        SitePackApproval, site_pack_approval, site_pack_subject,
    };
    let mut log = FailureLog::new("approval-requests", "workspace-pack-promotion");
    let _home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 'listings';\n");
    let captured = CapturedSitePacks::capture(&src).expect("capture");
    let pack = &captured.packs()[0];
    let set = OrgSitePackSet::for_workspace(workspace.path());
    let publisher = org_publisher();

    // Unreviewed: refused, one request raised, nothing written.
    let first = refusal(
        promote_site_packs(
            db,
            &harness.tenant,
            &captured,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    );
    log.record(format_args!("first={first:?}"));
    assert_eq!(first.code, SITE_PACK_UNAPPROVED);
    assert_eq!(first.requests.len(), 1, "one request per pack");
    let request_id = first.requests[0].clone();
    assert!(
        set.registry().versions("shop-tools").is_empty(),
        "nothing in the set"
    );
    assert!(set.history("shop-tools").unwrap().is_empty());

    let request = harness.get(&Caller::Person("person-1"), &request_id).await.expect("get");
    assert_eq!(request.category, "org.change");
    assert_eq!(request.step.kind, ApprovalStepKind::SitePackPromotion);
    assert_eq!(detail_of(&request, "packHash"), Some(pack.hash.clone()));
    assert_eq!(
        detail_of(&request, "extension"),
        Some(captured.identity().to_string())
    );
    assert_eq!(detail_of(&request, "orgSet"), Some(set.label()));

    // A person approving the pack's run in this workspace has not reviewed it
    // for the organization: the promotion still waits, on the same request.
    let subject = site_pack_subject(&captured, pack);
    let SitePackApproval::Raised { request_id: run_id } =
        site_pack_approval(db, &harness.tenant, &subject, "session:s1")
            .await
            .expect("run gate")
    else {
        panic!("the run gate raises its own request");
    };
    harness
        .person_with_grants_approves(&[RequestCategory::OrgChange], &run_id)
        .await;
    let still = refusal(
        promote_site_packs(
            db,
            &harness.tenant,
            &captured,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    );
    assert_eq!(still.code, SITE_PACK_UNAPPROVED);
    assert_eq!(
        still.requests,
        vec![request_id.clone()],
        "the pending request is reused"
    );
    assert!(set.registry().versions("shop-tools").is_empty());

    // A person holding org.change approves the promotion: the pack is in the
    // organization's set, with its version history.
    harness
        .person_with_grants_approves(&[RequestCategory::OrgChange], &request_id)
        .await;
    let promotion = done(
        promote_site_packs(
            db,
            &harness.tenant,
            &captured,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    );
    log.record(format_args!("promotion={promotion:?}"));
    assert!(!promotion.already_present);
    assert_eq!(
        set.registry().versions("shop-tools"),
        vec!["1.0.0".to_string()]
    );
    let verified = set.registry().verify("shop-tools", "1.0.0").expect("the set's copy verifies");
    assert_eq!(verified.identity(), &captured.identity());
    let history = set.history("shop-tools").unwrap();
    assert_eq!(history, promotion.history);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].pack, "shop");
    assert_eq!(history[0].pack_hash, pack.hash);
    assert_eq!(history[0].approval_request, request_id);
    assert_eq!(history[0].approved_by, "person-1");
    assert_eq!(history[0].promoted_by, "session:s1");

    // The promotion is audited.
    let audit = std::fs::read_to_string(ah_extensions::site_pack::site_pack_audit_log_path())
        .expect("the site-pack audit log");
    log.record(format_args!("audit={audit}"));
    assert!(audit.contains("\"promotion_refused\"") && audit.contains("\"promoted\""));
}

/// Publishing a pack outward is refused until its exact version is reviewed
/// (promoted with a person's `org.change` approval), then raises a
/// `publication.approve` request and sends nothing until a person holding that
/// grant approves it; the target then receives exactly the bytes the approved
/// hash covers.
#[tokio::test]
async fn pack_publish_needs_publication_approve() {
    use ah_extensions::site_pack::site_pack_hash;
    let mut log = FailureLog::new("approval-requests", "pack-publish");
    let _home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 'listings';\n");
    let captured = CapturedSitePacks::capture(&src).expect("capture");
    let set = OrgSitePackSet::for_workspace(workspace.path());
    let market = FakeMarketplace::default();

    // Not reviewed: refused, no publication request, nothing sent.
    let unreviewed = refusal(
        publish_site_packs(db, &harness.tenant, &captured, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    log.record(format_args!("unreviewed={unreviewed:?}"));
    assert_eq!(unreviewed.code, SITE_PACK_UNREVIEWED);
    assert!(unreviewed.requests.is_empty());
    assert!(market.received().is_empty());

    harness.promote_approved(&captured, &set).await;

    // Reviewed, not approved for publication: one publication.approve
    // request, nothing sent; asking again reuses it.
    let waiting = refusal(
        publish_site_packs(db, &harness.tenant, &captured, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    log.record(format_args!("waiting={waiting:?}"));
    assert_eq!(waiting.code, SITE_PACK_UNAPPROVED);
    assert_eq!(waiting.requests.len(), 1);
    let request_id = waiting.requests[0].clone();
    let request = harness.get(&Caller::Person("person-1"), &request_id).await.expect("get");
    assert_eq!(request.category, "publication.approve");
    assert_eq!(request.step.kind, ApprovalStepKind::SitePackPublication);
    assert_eq!(
        detail_of(&request, "target"),
        Some("fake-marketplace:market.example".to_string())
    );
    let approved_hash = detail_of(&request, "packHash").expect("the request names the hash");
    assert!(
        market.received().is_empty(),
        "nothing is sent before the approval"
    );
    let again = refusal(
        publish_site_packs(db, &harness.tenant, &captured, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    assert_eq!(again.requests, vec![request_id.clone()]);
    assert!(market.received().is_empty());

    // A person holding publication.approve approves: the target receives the
    // approved bytes, once.
    harness
        .person_with_grants_approves(&[RequestCategory::PublicationApprove], &request_id)
        .await;
    let publication = done(
        publish_site_packs(db, &harness.tenant, &captured, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    log.record(format_args!("publication={publication:?}"));
    let received = market.received();
    assert_eq!(received.len(), 1);
    let (identity, files) = &received[0];
    assert_eq!(identity, &captured.identity().to_string());
    assert_eq!(publication.version_identity, *identity);
    let pack = &captured.packs()[0].pack;
    assert_eq!(
        site_pack_hash("shop-tools", "1.0.0", pack, files).expect("hash of the sent bytes"),
        approved_hash,
        "the bytes sent are the bytes the person approved"
    );
}

/// Only a person decides a promotion or a publication, and only with that
/// purpose's own grant: an agent's credential, a person whose JWT carries the
/// agent role, and a person holding only the other grant are refused; no
/// caller can raise either kind through `POST /api/v1/approval-requests`.
#[tokio::test]
async fn site_pack_promotion_and_publication_need_a_person_with_their_own_grant() {
    let mut log = FailureLog::new("approval-requests", "site-pack-person-only");
    let _home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 'listings';\n");
    let captured = CapturedSitePacks::capture(&src).expect("capture");
    let set = OrgSitePackSet::for_workspace(workspace.path());
    let publisher = org_publisher();
    let market = FakeMarketplace::default();

    let promotion = refusal(
        promote_site_packs(
            db,
            &harness.tenant,
            &captured,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    )
    .requests[0]
        .clone();
    let refused_by = |id: &str, grants: &[RequestCategory], caller: Caller| {
        harness.person_holds(grants);
        let id = id.to_string();
        let harness = &harness;
        async move { harness.decide(&caller, &id, approve(None)).await }
    };

    for (caller, label) in [
        (Caller::Agent(AGENT_TASK), "an agent"),
        (Caller::PersonWithAgentRole("bot-1"), "an agent-role JWT"),
    ] {
        let decided = refused_by(&promotion, &[RequestCategory::OrgChange], caller).await;
        log.record(format_args!("{label} on the promotion: {decided:?}"));
        assert!(
            matches!(
                decided,
                Err(ServerError::NotFound(_) | ServerError::Forbidden(_))
            ),
            "{label} cannot approve a promotion: {decided:?}"
        );
    }
    let wrong = refused_by(
        &promotion,
        &[
            RequestCategory::PublicationApprove,
            RequestCategory::SpendApprove,
            RequestCategory::LegalApprove,
        ],
        Caller::Person("person-2"),
    )
    .await;
    assert!(
        matches!(&wrong, Err(ServerError::Forbidden(message)) if message.contains("org.change")),
        "publication.approve does not promote into the organization's set: {wrong:?}"
    );
    assert!(set.registry().versions("shop-tools").is_empty());

    harness
        .person_with_grants_approves(&[RequestCategory::OrgChange], &promotion)
        .await;
    done(
        promote_site_packs(
            db,
            &harness.tenant,
            &captured,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    );
    let publication = refusal(
        publish_site_packs(db, &harness.tenant, &captured, &set, &market, "session:s1")
            .await
            .expect("publish"),
    )
    .requests[0]
        .clone();
    for (caller, label) in [
        (Caller::Agent(AGENT_TASK), "an agent"),
        (Caller::PersonWithAgentRole("bot-1"), "an agent-role JWT"),
    ] {
        let decided =
            refused_by(&publication, &[RequestCategory::PublicationApprove], caller).await;
        log.record(format_args!("{label} on the publication: {decided:?}"));
        assert!(
            matches!(
                decided,
                Err(ServerError::NotFound(_) | ServerError::Forbidden(_))
            ),
            "{label} cannot approve a publication: {decided:?}"
        );
    }
    let wrong = refused_by(
        &publication,
        &[RequestCategory::OrgChange],
        Caller::Person("person-2"),
    )
    .await;
    assert!(
        matches!(&wrong, Err(ServerError::Forbidden(message)) if message.contains("publication.approve")),
        "org.change does not publish outward: {wrong:?}"
    );
    assert!(
        market.received().is_empty(),
        "nothing sent after refused decisions"
    );

    // Neither kind can be raised through REST, under any category.
    for kind in [
        ApprovalStepKind::SitePackPromotion,
        ApprovalStepKind::SitePackPublication,
    ] {
        for category in ["publication.approve", "spend.approve", "org.change"] {
            let mut forged = request_for(
                ApprovalStep {
                    kind,
                    summary: "publish the shop pack".into(),
                    counterparty: None,
                    template: None,
                    template_fields: None,
                    rendered_from_template: false,
                    text: None,
                    details: vec![ApprovalDetail {
                        label: "packHash".into(),
                        value: "hash-forged".into(),
                    }],
                    site: None,
                    amount_minor: None,
                    currency: None,
                },
                None,
            );
            forged.category = category.to_string();
            let raised = harness.agent_raises(forged).await;
            assert!(
                matches!(raised, Err(ServerError::BadRequest(_))),
                "no caller raises a {kind:?} request ({category}): {raised:?}"
            );
        }
    }
}

/// A changed pack is a new version: neither its promotion nor its publication
/// is covered by the approvals of the version before it, and the same
/// Extension version with other bytes cannot replace the one in the set.
#[tokio::test]
async fn changed_pack_needs_promotion_and_publication_approval_again() {
    let mut log = FailureLog::new("approval-requests", "changed-pack");
    let _home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let set = OrgSitePackSet::for_workspace(workspace.path());
    let publisher = org_publisher();
    let market = FakeMarketplace::default();

    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 'listings';\n");
    let first = CapturedSitePacks::capture(&src).expect("capture");
    harness.promote_approved(&first, &set).await;
    let id = refusal(
        publish_site_packs(db, &harness.tenant, &first, &set, &market, "session:s1")
            .await
            .expect("publish"),
    )
    .requests[0]
        .clone();
    harness
        .person_with_grants_approves(&[RequestCategory::PublicationApprove], &id)
        .await;
    done(
        publish_site_packs(db, &harness.tenant, &first, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    assert_eq!(market.received().len(), 1);

    // The same version with a changed script: refused before any request,
    // since the set's 1.0.0 never changes.
    write_workspace_pack(workspace.path(), "1.0.0", "return 'listings and bids';\n");
    let same_version = CapturedSitePacks::capture(&src).expect("capture");
    assert_ne!(same_version.packs()[0].hash, first.packs()[0].hash);
    let conflict = refusal(
        promote_site_packs(
            db,
            &harness.tenant,
            &same_version,
            &set,
            &publisher,
            "session:s1",
        )
        .await
        .expect("promote"),
    );
    log.record(format_args!("conflict={conflict:?}"));
    assert_eq!(conflict.code, SITE_PACK_VERSION_CONFLICT);
    assert!(conflict.requests.is_empty());
    let unreviewed = refusal(
        publish_site_packs(
            db,
            &harness.tenant,
            &same_version,
            &set,
            &market,
            "session:s1",
        )
        .await
        .expect("publish"),
    );
    assert_eq!(unreviewed.code, SITE_PACK_UNREVIEWED);

    // A new version: its promotion waits on a new request, then its
    // publication on another.
    write_workspace_pack(workspace.path(), "1.1.0", "return 'listings and bids';\n");
    let second = CapturedSitePacks::capture(&src).expect("capture");
    let promotion = refusal(
        promote_site_packs(db, &harness.tenant, &second, &set, &publisher, "session:s1")
            .await
            .expect("promote"),
    );
    log.record(format_args!("second promotion={promotion:?}"));
    assert_eq!(promotion.code, SITE_PACK_UNAPPROVED);
    assert_eq!(
        set.registry().versions("shop-tools"),
        vec!["1.0.0".to_string()]
    );
    harness
        .person_with_grants_approves(&[RequestCategory::OrgChange], &promotion.requests[0])
        .await;
    done(
        promote_site_packs(db, &harness.tenant, &second, &set, &publisher, "session:s1")
            .await
            .expect("promote"),
    );
    let publication = refusal(
        publish_site_packs(db, &harness.tenant, &second, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    log.record(format_args!("second publication={publication:?}"));
    assert_eq!(publication.code, SITE_PACK_UNAPPROVED);
    assert_ne!(
        publication.requests,
        vec![id],
        "a new request for the new version"
    );
    assert_eq!(
        market.received().len(),
        1,
        "the new version is not sent yet"
    );
    harness
        .person_with_grants_approves(
            &[RequestCategory::PublicationApprove],
            &publication.requests[0],
        )
        .await;
    done(
        publish_site_packs(db, &harness.tenant, &second, &set, &market, "session:s1")
            .await
            .expect("publish"),
    );
    let received = market.received();
    assert_eq!(received.len(), 2);
    assert_eq!(received[1].0, second.identity().to_string());
}

/// The organization's set keeps every promoted version: a later version adds
/// its own record and artifact and leaves the earlier ones (their hashes,
/// their approvals, their bytes) as they were; a rejected version is not in
/// the history.
#[tokio::test]
async fn org_set_history_keeps_earlier_versions() {
    let mut log = FailureLog::new("approval-requests", "org-set-history");
    let _home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let db = harness.state.db.as_ref();
    let set = OrgSitePackSet::for_workspace(workspace.path());
    let publisher = org_publisher();

    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 1;\n");
    let first = CapturedSitePacks::capture(&src).expect("capture");
    let after_first = harness.promote_approved(&first, &set).await.history;
    write_workspace_pack(workspace.path(), "1.1.0", "return 2;\n");
    let second = CapturedSitePacks::capture(&src).expect("capture");
    harness.promote_approved(&second, &set).await;

    // A third version a person rejects stays out of the set and the history.
    write_workspace_pack(workspace.path(), "1.2.0", "return 3;\n");
    let third = CapturedSitePacks::capture(&src).expect("capture");
    let pending = refusal(
        promote_site_packs(db, &harness.tenant, &third, &set, &publisher, "session:s1")
            .await
            .expect("promote"),
    );
    harness.person_holds(&[RequestCategory::OrgChange]);
    harness
        .decide(
            &Caller::Person("person-1"),
            &pending.requests[0],
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Reject,
                edited_text: None,
                reason: Some("the script bids".into()),
            },
        )
        .await
        .expect("reject");
    let rejected = refusal(
        promote_site_packs(db, &harness.tenant, &third, &set, &publisher, "session:s1")
            .await
            .expect("promote"),
    );
    log.record(format_args!("rejected={rejected:?}"));
    assert!(
        rejected.message.contains("rejected by person-1"),
        "{}",
        rejected.message
    );
    assert_eq!(
        rejected.requests, pending.requests,
        "no new request for a rejected version"
    );

    let history = set.history("shop-tools").unwrap();
    log.record(format_args!("history={history:#?}"));
    assert_eq!(history.len(), 2);
    assert_eq!(
        history[0], after_first[0],
        "the first version's record is unchanged"
    );
    assert_eq!(history[0].pack_hash, first.packs()[0].hash);
    assert_eq!(history[1].pack_hash, second.packs()[0].hash);
    assert_ne!(history[0].approval_request, history[1].approval_request);
    assert_eq!(
        set.registry().versions("shop-tools"),
        vec!["1.0.0".to_string(), "1.1.0".to_string()]
    );
    for (version, captured) in [("1.0.0", &first), ("1.1.0", &second)] {
        let verified = set.registry().verify("shop-tools", version).expect("verifies");
        assert_eq!(verified.identity(), &captured.identity());
    }
}

/// `POST /api/v1/extensions/publish` takes an Extension declaring site packs
/// through the same gates: outward it is refused until reviewed and approved
/// and the registry receives nothing; the generic publish never writes it.
#[tokio::test]
async fn rest_publish_of_a_site_pack_waits_for_the_gates() {
    use ah_rest_api_contract::PublishExtensionRequest;
    use ah_rest_server::handlers::extensions::publish_extra;
    let mut log = FailureLog::new("approval-requests", "rest-publish-site-pack");
    let home = scratch_home();
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::new().await;
    let src = write_workspace_pack(workspace.path(), "1.0.0", "return 'listings';\n");
    let market = home.path().join("market");

    let outward = publish_extra(
        Extension(harness.tenant.clone()),
        Extension(Caller::Agent(AGENT_TASK).principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        Caller::Agent(AGENT_TASK).sdk(),
        State(harness.state.clone()),
        Json(PublishExtensionRequest {
            path: src.display().to_string(),
            requester: "person-1".into(),
            org_internal: false,
            marketplace: Some(market.display().to_string()),
        }),
    )
    .await;
    log.record(format_args!(
        "outward={:?}",
        outward.as_ref().map(|json| &json.0)
    ));
    assert!(
        matches!(&outward, Err(ServerError::Forbidden(message)) if message.contains(SITE_PACK_UNREVIEWED)),
        "an unreviewed pack is not published: {:?}",
        outward.as_ref().map(|json| &json.0)
    );
    assert!(
        ah_extensions::Registry::new(&market).versions("shop-tools").is_empty(),
        "the registry received nothing"
    );

    // The generic publish primitive refuses a site-pack Extension outright,
    // whatever grant its requester claims.
    let org = ah_extensions::OrgContext::solo();
    let audit = ah_extensions::audit::CollectingAuditSink::new();
    let refused = ah_extensions::manage::publish_extra(
        ah_extensions::manage::PublishRequest {
            path: &src,
            registry_root: &market,
            target: ah_extensions::manage::PublishTarget::OrgInternal,
            requester: "person-1",
            org: &org,
            publisher: &org_publisher(),
        },
        &audit,
    );
    let message = format!("{:#}", refused.expect_err("refused"));
    assert!(message.contains("site-pack promote"), "{message}");
    assert_eq!(audit.records().len(), 1, "the refusal is audited");
    assert!(ah_extensions::Registry::new(&market).versions("shop-tools").is_empty());
}

// ---------------------------------------------------------------------------
// The capability policy (APR-AREQ7 to APR-AREQ11; milestone AQ11)

/// Two catalog workspaces of the default tenant.
const WORKSPACE_A: &str = "ws_01JCQHK6ADDPXFQ7T2DSN87XXF";
const WORKSPACE_B: &str = "ws_01JC68GJ02SBFGKMRERN53HNDA";

/// The grants of a person who may change policies and grant every step.
fn admin_grants() -> Vec<RequestCategory> {
    let mut grants = approver_grants();
    grants.push(RequestCategory::OrgChange);
    grants
}

/// The grants of a person who approves every step and does not hold
/// `org.change`.
fn approver_grants() -> Vec<RequestCategory> {
    vec![
        RequestCategory::PublicationApprove,
        RequestCategory::SpendApprove,
        RequestCategory::LegalApprove,
    ]
}

/// The agent's SDK token for one session of [`AGENT_TASK`] only.
fn session_agent_context(session_id: &str) -> SdkAuthContext {
    SdkAuthContext {
        session_id: Some(session_id.to_string()),
        ..agent_context(AGENT_TASK)
    }
}

impl Harness {
    /// Register catalog workspace `uid` in the tenant.
    async fn catalog_workspace(&self, uid: &str) {
        let org_id = self.tenant.org_id().as_str().to_string();
        let mut tx = self.state.db.begin_tenant_tx(&org_id).await.expect("tenant tx");
        ah_local_db::WorkspaceCatalog::create(tx.as_mut(), &org_id, None, uid, uid)
            .await
            .expect("create the catalog workspace");
        tx.commit().await.expect("commit");
    }

    /// A session of [`AGENT_TASK`] that runs for catalog workspace `uid`.
    async fn session_in(&self, uid: &str) -> String {
        let session_id = self.session().await;
        let org_id = self.tenant.org_id().as_str().to_string();
        let mut tx = self.state.db.begin_tenant_tx(&org_id).await.expect("tenant tx");
        let recorded =
            ah_local_db::WorkspaceReferences::record(tx.as_mut(), "sessions", &session_id, uid)
                .await
                .expect("record the session's workspace");
        tx.commit().await.expect("commit");
        assert!(recorded, "the session records workspace {uid}");
        session_id
    }

    fn policy_headers(&self, caller: &Caller, if_match: Option<u64>) -> axum::http::HeaderMap {
        let mut headers = self.headers(caller);
        if let Some(revision) = if_match {
            headers.insert(
                axum::http::header::IF_MATCH,
                format!("\"{revision}\"").parse().expect("header"),
            );
        }
        headers
    }

    /// `PUT /capability-policy/{scope}?workspace=` with `update` as sent.
    async fn put_policy_in(
        &self,
        caller: &Caller,
        scope: &str,
        workspace: Option<&str>,
        update: serde_json::Value,
        if_match: Option<u64>,
    ) -> Result<CapabilityPolicy, ServerError> {
        let update: ah_rest_api_contract::CapabilityPolicyUpdate =
            serde_json::from_value(update).expect("an update body");
        Box::pin(put_capability_policy(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(scope.to_string()),
            Query(ah_rest_api_contract::CapabilityPolicyQuery {
                workspace: workspace.map(str::to_string),
            }),
            self.policy_headers(caller, if_match),
            Json(update),
        ))
        .await
        .map(|json| json.0)
    }

    /// `PATCH /capability-policy/{scope}?workspace=` with a JSON merge patch.
    async fn patch_policy_in(
        &self,
        caller: &Caller,
        scope: &str,
        workspace: Option<&str>,
        patch: serde_json::Value,
        if_match: Option<u64>,
    ) -> Result<CapabilityPolicy, ServerError> {
        let mut headers = self.policy_headers(caller, if_match);
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            "application/merge-patch+json".parse().expect("header"),
        );
        Box::pin(patch_capability_policy(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(scope.to_string()),
            Query(ah_rest_api_contract::CapabilityPolicyQuery {
                workspace: workspace.map(str::to_string),
            }),
            headers,
            axum::body::Bytes::from(serde_json::to_vec(&patch).expect("patch")),
        ))
        .await
        .map(|json| json.0)
    }

    /// The workspace policy `GET /capability-policy?workspace=` serves.
    async fn workspace_policy_of(&self, workspace: Option<&str>) -> CapabilityPolicy {
        let mut both = get_capability_policy(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(ah_rest_api_contract::CapabilityPolicyQuery {
                workspace: workspace.map(str::to_string),
            }),
        )
        .await
        .expect("policies")
        .0;
        both.pop().expect("the workspace policy")
    }

    /// `GET /sessions/{id}/capability-policy` as `principal` and `sdk` call it.
    async fn session_policy_as(
        &self,
        principal: RequestPrincipal,
        sdk: Option<SdkAuthContext>,
        session_id: &str,
    ) -> Result<serde_json::Value, ServerError> {
        get_session_capability_policy(
            Extension(self.tenant.clone()),
            Extension(principal),
            Extension(AuthenticatedTenantPrincipal::default()),
            sdk.map(Extension),
            State(self.state.clone()),
            Path(session_id.to_string()),
        )
        .await
        .map(|json| serde_json::to_value(json.0).expect("encode"))
    }
}

fn ceiling_json(capability: &str, counterparties: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "capability": capability,
        "limits": { "counterparties": counterparties }
    })
}

fn message_approved_to(counterparties: &[&str]) -> GrantSpec {
    spec(
        Capability::MessageApproved,
        CapabilityLimits {
            counterparties: names(counterparties),
            ..limits()
        },
        Some(0),
    )
}

/// The policy is kept per workspace (APR-AREQ11): a grant is checked against
/// the ceiling of its session's workspace, a workspace with no policy of its
/// own uses the tenant's, and `org.change` for a workspace's policy is
/// checked against that workspace's org configuration.
#[tokio::test]
async fn workspace_policy_is_read_from_the_steps_workspace() {
    let mut log = FailureLog::new("approval-requests", "workspace-policy-per-workspace");
    let harness = Harness::new().await;
    harness.catalog_workspace(WORKSPACE_A).await;
    harness.catalog_workspace(WORKSPACE_B).await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());

    // The tenant default allows messaging anyone; A and B each allow only
    // their own approved counterparty.
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "ceiling": [ ceiling_json("message_new", &[]), ceiling_json("message_approved", &["seller-a@example.test", "seller-b@example.test"]) ]
            }),
            None,
        )
        .await
        .expect("set the tenant default");
    for (uid, seller) in [
        (WORKSPACE_A, "seller-a@example.test"),
        (WORKSPACE_B, "seller-b@example.test"),
    ] {
        harness
            .put_policy_in(
                &admin,
                "workspace",
                Some(uid),
                serde_json::json!({ "ceiling": [ ceiling_json("message_approved", &[seller]) ] }),
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("set {uid}'s policy: {error:?}"));
    }
    let in_a = harness.session_in(WORKSPACE_A).await;
    let in_b = harness.session_in(WORKSPACE_B).await;
    let in_none = harness.session().await;
    log.record(format_args!("sessions: a={in_a} b={in_b} none={in_none}"));

    // A grant in A is checked against A's ceiling, one in B against B's.
    harness
        .grant_specs(&in_a, vec![message_approved_to(&["seller-a@example.test"])])
        .await
        .expect("A's ceiling allows A's seller");
    let refused = harness
        .grant_specs(&in_a, vec![message_approved_to(&["seller-b@example.test"])])
        .await
        .expect_err("A's ceiling does not allow B's seller");
    log.record(format_args!("A, B's seller: {refused:?}"));
    assert!(matches!(refused, ServerError::Forbidden(_)), "{refused:?}");
    harness
        .grant_specs(&in_b, vec![message_approved_to(&["seller-b@example.test"])])
        .await
        .expect("B's ceiling allows B's seller");
    assert!(
        harness
            .grant_specs(&in_b, vec![message_approved_to(&["seller-a@example.test"])])
            .await
            .is_err(),
        "B's ceiling does not allow A's seller"
    );
    // A's own policy replaced the ceiling it started from, so messaging
    // anyone is not grantable there; a session of no workspace uses the
    // tenant default, which allows it.
    assert!(
        harness
            .grant_specs(&in_a, vec![spec(Capability::MessageNew, limits(), Some(0))])
            .await
            .is_err(),
        "A's ceiling has no message_new"
    );
    harness
        .grant_specs(
            &in_none,
            vec![spec(Capability::MessageNew, limits(), Some(0))],
        )
        .await
        .expect("the tenant default allows message_new");

    // Reads: A's own, B's own, and a workspace with none served the tenant
    // default, marked inherited.
    let policy_a = harness.workspace_policy_of(Some(WORKSPACE_A)).await;
    assert_eq!(policy_a.workspace.as_deref(), Some(WORKSPACE_A));
    assert!(!policy_a.inherited);
    assert_eq!(policy_a.policy.ceiling.len(), 1);
    let fallback = harness.workspace_policy_of(None).await;
    assert_eq!(fallback.policy.ceiling.len(), 2);

    // A person holding org.change only in B's org configuration changes B's
    // policy and neither A's nor the tenant default.
    harness.person_holds(&approver_grants());
    harness
        .resolver
        .set_workspace_authority(WORKSPACE_B, person_authority(&admin_grants()));
    harness
        .put_policy_in(
            &admin,
            "workspace",
            Some(WORKSPACE_B),
            serde_json::json!({ "ceiling": [] }),
            None,
        )
        .await
        .expect("org.change in B changes B's policy");
    for workspace in [Some(WORKSPACE_A), None] {
        let refused = harness
            .put_policy_in(
                &admin,
                "workspace",
                workspace,
                serde_json::json!({ "ceiling": [] }),
                None,
            )
            .await
            .expect_err("org.change only in B");
        log.record(format_args!("{workspace:?}: {refused:?}"));
        assert!(
            matches!(refused, ServerError::Forbidden(ref why) if why.contains("org.change")),
            "{refused:?}"
        );
    }
    assert_eq!(
        harness.workspace_policy_of(Some(WORKSPACE_A)).await.policy.ceiling.len(),
        1,
        "A's policy is unchanged"
    );
    // A workspace the catalog does not hold is not found.
    let unknown = harness
        .put_policy_in(
            &admin,
            "workspace",
            Some("ws_01JC0000000000000000000000"),
            serde_json::json!({}),
            None,
        )
        .await
        .expect_err("not in the catalog");
    assert!(matches!(unknown, ServerError::NotFound(_)), "{unknown:?}");
}

/// `PUT` keeps every field the body leaves out and replaces the ones it
/// sends; `PATCH` changes one entry at a time; a write based on an older
/// revision is `409` and changes nothing (APR-AREQ11).
#[tokio::test]
async fn policy_put_keeps_fields_the_body_leaves_out() {
    let mut log = FailureLog::new("approval-requests", "policy-put-keeps-fields");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let full = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "ceiling": [ ceiling_json("message_new", &[]) ],
                "defaults": [ { "capability": "message_new", "cancelWindowSeconds": 0 } ],
                "profiles": { "procurement": [ { "capability": "message_new" } ] },
                "templates": { "intro": { "body": "Dear {{seller}}, a quote please." } },
                "effects": {
                    "message_new": { "effect": "unattended" },
                    "solve_captcha": { "effect": "approval" }
                }
            }),
            None,
        )
        .await
        .expect("set every field");
    log.record(format_args!(
        "revision after the full write: {}",
        full.revision
    ));
    assert_eq!(full.revision, 1);

    // A PUT naming only the ceiling keeps the rest.
    let narrowed = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "ceiling": [ ceiling_json("solve_captcha", &[]) ] }),
            Some(1),
        )
        .await
        .expect("a ceiling-only write");
    assert_eq!(narrowed.revision, 2);
    assert_eq!(narrowed.policy.ceiling.len(), 1);
    assert_eq!(
        narrowed.policy.ceiling[0].capability,
        Capability::SolveCaptcha
    );
    assert_eq!(
        narrowed.policy.defaults, full.policy.defaults,
        "defaults kept"
    );
    assert_eq!(
        narrowed.policy.profiles, full.policy.profiles,
        "profiles kept"
    );
    assert_eq!(
        narrowed.policy.templates, full.policy.templates,
        "templates kept"
    );
    assert_eq!(narrowed.policy.effects, full.policy.effects, "effects kept");

    // An empty list clears that field only.
    let cleared = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "profiles": {} }),
            None,
        )
        .await
        .expect("clear the profiles");
    assert!(cleared.policy.profiles.is_empty());
    assert_eq!(cleared.policy.defaults, full.policy.defaults);
    assert_eq!(cleared.revision, 3);

    // A merge patch removing one entry keeps the others.
    let patched = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "solve_captcha": null } }),
            Some(3),
        )
        .await
        .expect("remove one entry");
    assert_eq!(patched.revision, 4);
    assert_eq!(
        patched.policy.effects.keys().cloned().collect::<Vec<_>>(),
        vec!["message_new".to_string()]
    );
    assert_eq!(
        patched.policy.ceiling, narrowed.policy.ceiling,
        "the ceiling kept"
    );

    // Writes based on an older revision change nothing.
    for stale in [
        harness
            .put_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "ceiling": [] }),
                Some(2),
            )
            .await,
        harness
            .patch_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { "message_new": null } }),
                Some(3),
            )
            .await,
    ] {
        let error = stale.expect_err("a stale revision");
        log.record(format_args!("stale: {error:?}"));
        assert!(matches!(error, ServerError::Conflict(_)), "{error:?}");
    }
    let now = harness.workspace_policy_of(None).await;
    assert_eq!(now.revision, 4);
    assert_eq!(now.policy, patched.policy, "nothing changed");
    // Each accepted change is audited with both revisions.
    let changes: Vec<_> = now
        .audit
        .iter()
        .filter(|entry| entry.event == ApprovalAuditEvent::PolicyChanged)
        .filter_map(|entry| entry.policy_change.as_ref())
        .map(|change| (change.revision_before, change.revision_after))
        .collect();
    assert_eq!(changes, vec![(0, 1), (1, 2), (2, 3), (3, 4)]);
}

/// A session's own agent credential reads its effective policy, and nothing
/// of another session's or the full policy (APR-AREQ11).
#[tokio::test]
async fn session_reads_its_effective_policy_with_its_agent_credential() {
    let mut log = FailureLog::new("approval-requests", "session-effective-policy");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let set = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "ceiling": [ ceiling_json("message_new", &[]), ceiling_json("message_approved", &["seller-a@example.test"]) ],
                "profiles": { "procurement": [ { "capability": "message_new" } ] },
                "effects": { "message_new": { "effect": "unattended" } }
            }),
            None,
        )
        .await
        .expect("set the policy");
    let own = harness.session().await;
    let sibling = harness.session().await;
    let foreign = harness.task_session("task-other").await;
    // Another session's grant, which the agent must not see.
    harness
        .grant_specs(
            &sibling,
            vec![message_approved_to(&["seller-a@example.test"])],
        )
        .await
        .expect("grant the sibling");

    let read = harness
        .session_policy_as(
            RequestPrincipal::default(),
            Some(agent_context(AGENT_TASK)),
            &own,
        )
        .await
        .expect("the agent reads its own session's effective policy");
    log.record(format_args!("effective: {read}"));
    assert_eq!(read["revision"], set.revision);
    let message_new = read["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|op| op["capability"] == "message_new")
        .expect("message_new");
    assert_eq!(message_new["effect"], "unattended");
    assert_eq!(message_new["source"]["kind"], "entry");
    assert_eq!(message_new["source"]["key"], "message_new");
    let pay = read["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["capability"] == "pay")
        .expect("pay");
    assert_eq!(pay["effect"], "approval");
    // No budgets, grants, profiles, limits or audit entries. Capability names
    // are left out of the text searched: a tool capability names its tool
    // (`contracts.diff.docusign_pandadoc_legal.legal_clauses_diff` holds
    // "uses"), which is not a field of the answer.
    let mut scrubbed = read.clone();
    for op in scrubbed["operations"].as_array_mut().expect("operations") {
        op["capability"] = serde_json::Value::Null;
    }
    let text = scrubbed.to_string();
    for absent in [
        "audit", "uses", "profiles", "limits", "ceiling", "grant", "seller-a",
    ] {
        assert!(
            !text.contains(absent),
            "the effective policy shows {absent}: {text}"
        );
    }

    // A deny spec of the session makes an unattended capability approval for
    // it.
    harness
        .grant_specs(
            &own,
            vec![GrantSpec {
                deny: true,
                ..spec(Capability::MessageNew, limits(), None)
            }],
        )
        .await
        .expect("narrow the session");
    let narrowed = harness
        .session_policy_as(
            RequestPrincipal::default(),
            Some(agent_context(AGENT_TASK)),
            &own,
        )
        .await
        .expect("read again");
    let message_new = narrowed["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["capability"] == "message_new")
        .expect("message_new");
    assert_eq!(message_new["effect"], "approval");
    assert_eq!(message_new["source"]["kind"], "sessionDeny");

    // Another task's session, another session of a session-scoped token, and
    // the full policy are refused.
    for (sdk, session) in [
        (agent_context(AGENT_TASK), foreign.as_str()),
        (session_agent_context(&own), sibling.as_str()),
    ] {
        let refused = harness
            .session_policy_as(RequestPrincipal::default(), Some(sdk), session)
            .await
            .expect_err("not the agent's own session");
        log.record(format_args!("{session}: {refused:?}"));
        assert!(matches!(refused, ServerError::Forbidden(_)), "{refused:?}");
    }
    harness
        .session_policy_as(
            RequestPrincipal::default(),
            Some(session_agent_context(&own)),
            &own,
        )
        .await
        .expect("a session-scoped token reads its own session");
    let full = get_capability_policy(
        Extension(harness.tenant.clone()),
        Extension(RequestPrincipal::default()),
        Extension(AuthenticatedTenantPrincipal::default()),
        Some(Extension(agent_context(AGENT_TASK))),
        State(harness.state.clone()),
        Query(Default::default()),
    )
    .await
    .expect_err("the full policy is a person's");
    assert!(matches!(full, ServerError::Forbidden(_)), "{full:?}");
    // A person reads any session's.
    harness
        .session_policy_as(Caller::Person("operator").principal(), None, &foreign)
        .await
        .expect("a person reads it");
    // The answers about a held step carry the policy revision to the agent.
    let held = harness
        .raise_in(
            &own,
            "publication.approve",
            message_step(None, "seller-a@example.test", "Hello."),
        )
        .await
        .expect("a held message");
    assert_eq!(held.policy_revision, Some(set.revision), "{held:?}");
}

fn offer_step(seller: &str, amount_minor: u64, currency: &str) -> ApprovalStep {
    ApprovalStep {
        kind: ApprovalStepKind::Offer,
        summary: format!("Accept {seller}'s offer"),
        counterparty: Some(seller.to_string()),
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: vec![ApprovalDetail {
            label: "price".into(),
            value: format!("{amount_minor} {currency}"),
        }],
        site: None,
        amount_minor: Some(amount_minor),
        currency: Some(currency.to_string()),
    }
}

fn captcha_step(site: &str) -> ApprovalStep {
    ApprovalStep {
        kind: ApprovalStepKind::Captcha,
        summary: format!("Solve the captcha on {site}"),
        counterparty: None,
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: Vec::new(),
        site: Some(site.to_string()),
        amount_minor: None,
        currency: None,
    }
}

/// Spend limits: a per-step cap and a cap per day, in `currency`.
fn spend_caps(per_step: u64, per_day: u64, currency: &str) -> serde_json::Value {
    serde_json::json!({
        "maxPerStepMinor": per_step,
        "periodCap": { "maxMinor": per_day, "windowSeconds": 86400 },
        "currency": currency
    })
}

/// An instant `hours` from now, as the sweep compares it.
fn sweep_at(hours: i64) -> String {
    in_hours(hours)
}

impl Harness {
    /// A request raised by the agent for `session`, of `category`.
    async fn raise_in(
        &self,
        session: &str,
        category: &str,
        step: ApprovalStep,
    ) -> Result<ApprovalRequest, ServerError> {
        let mut request = request_for(step, Some(session.to_string()));
        request.category = category.to_string();
        Box::pin(self.agent_raises(request)).await
    }

    async fn request(&self, id: &str) -> ApprovalRequest {
        self.get(&Caller::Person("operator"), id).await.expect("read the request")
    }

    async fn count_requests(&self) -> usize {
        list_approval_requests(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(ApprovalListQuery::default()),
        )
        .await
        .expect("list")
        .0
        .items
        .len()
    }

    async fn capabilities_of(
        &self,
        workspace: &str,
    ) -> Vec<ah_rest_api_contract::CapabilitySummary> {
        ah_rest_server::handlers::capability_policy::list_capabilities(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(ah_rest_api_contract::CapabilityListQuery {
                workspace: Some(workspace.to_string()),
                family: None,
                class: None,
            }),
        )
        .await
        .expect("capabilities")
        .0
    }

    async fn pending_settlements(
        &self,
        settle: Option<Vec<String>>,
    ) -> Result<ah_rest_api_contract::PendingSettlements, ServerError> {
        self.pending_settlements_as(&Caller::Person("operator"), settle).await
    }

    async fn pending_settlements_as(
        &self,
        caller: &Caller,
        settle: Option<Vec<String>>,
    ) -> Result<ah_rest_api_contract::PendingSettlements, ServerError> {
        if let Some(request_ids) = settle {
            Box::pin(
                ah_rest_server::handlers::capability_policy::settle_pending_requests(
                    Extension(self.tenant.clone()),
                    Extension(caller.principal()),
                    Extension(AuthenticatedTenantPrincipal::default()),
                    caller.sdk(),
                    State(self.state.clone()),
                    Path("workspace".to_string()),
                    Query(Default::default()),
                    self.headers(caller),
                    Json(ah_rest_api_contract::SettlePendingRequests { request_ids }),
                ),
            )
            .await
            .map(|json| json.0)
        } else {
            ah_rest_server::handlers::capability_policy::list_pending_settlements(
                Extension(self.tenant.clone()),
                Extension(caller.principal()),
                Extension(AuthenticatedTenantPrincipal::default()),
                caller.sdk(),
                State(self.state.clone()),
                Path("workspace".to_string()),
                Query(Default::default()),
            )
            .await
            .map(|json| json.0)
        }
    }

    async fn sweep(&self, hours: i64) -> Vec<String> {
        Box::pin(run_granted_step_sweep_at(&self.state, sweep_at(hours))).await
    }
}

fn decision_kind(request: &ApprovalRequest) -> Option<ah_rest_api_contract::DecisionKind> {
    request.decision.as_ref().map(|decision| decision.settled_by())
}

/// A limit field no matched capability can take, or any limit on a read
/// capability, is refused when the policy is written; a step in another
/// currency than the limits' is outside them (APR-AREQ9).
#[tokio::test]
async fn policy_write_refuses_limits_that_cannot_apply() {
    let mut log = FailureLog::new("approval-requests", "policy-limits-that-cannot-apply");
    let mut harness = Harness::new().await;
    // A registry with one connector read capability, as Department SaaS
    // Connectors registers them.
    harness.state.capability_registry = Arc::new(ServedCapabilityRegistry::fixed(
        ah_rest_api_contract::CapabilityRegistry::steps()
            .with([ah_rest_api_contract::RegistryEntry {
                name: "cms.posts.read".to_string(),
                family: "cms".to_string(),
                class: ah_rest_api_contract::CapabilityClass::Read,
                bundle: RequestCategory::PublicationApprove,
                refines: None,
                default_cancel_window_seconds: 0,
                limit_fields: Vec::new(),
                tiers: vec!["read_only".to_string()],
                has_trigger_operation: true,
                level: None,
                member_of: None,
                members: Vec::new(),
            }])
            .expect("registry"),
    ));
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    for (effects, names) in [
        (
            serde_json::json!({ "pay": { "effect": "approval", "limits": { "templates": ["intro-quote"] } } }),
            "templates",
        ),
        (
            serde_json::json!({ "sign": { "effect": "approval", "limits": spend_caps(100, 500, "EUR") } }),
            "amount",
        ),
        (
            serde_json::json!({ "cms.posts.read": { "effect": "unattended", "limits": { "sites": ["shop.example.test"] } } }),
            "read or local",
        ),
    ] {
        let refused = harness
            .put_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": effects }),
                None,
            )
            .await
            .expect_err("an inapplicable limit");
        log.record(format_args!("{effects}: {refused:?}"));
        assert!(
            matches!(refused, ServerError::BadRequest(ref why) if why.contains(names)),
            "{refused:?}"
        );
        assert_eq!(
            harness.workspace_policy_of(None).await.revision,
            0,
            "nothing written"
        );
    }

    // An unattended accept_offer entry in EUR settles an offer in EUR and
    // not one in USD, which goes to a person.
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "effects": { "accept_offer": { "effect": "unattended", "limits": spend_caps(100_000, 500_000, "EUR"), "cancelWindowSeconds": 0 } }
            }),
            None,
        )
        .await
        .expect("an unattended offer entry in EUR");
    let session = harness.session().await;
    let usd = harness
        .raise_in(
            &session,
            "spend.approve",
            offer_step("seller-a@example.test", 5_000, "USD"),
        )
        .await
        .expect("raise an offer in USD");
    log.record(format_args!("usd: {usd:?}"));
    assert_eq!(usd.status, LoginStatus::Pending);
    assert!(usd.decision.is_none() && usd.pending_policy.is_none());
    assert!(
        usd.audit.iter().any(|entry| entry.event == ApprovalAuditEvent::LimitExceeded
            && entry
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("limit_exceeded") && d.contains("currency"))),
        "{usd:?}"
    );
    let eur = harness
        .raise_in(
            &session,
            "spend.approve",
            offer_step("seller-a@example.test", 5_000, "EUR"),
        )
        .await
        .expect("raise an offer in EUR");
    assert_eq!(eur.status, LoginStatus::Completed, "{eur:?}");
    assert_eq!(
        decision_kind(&eur),
        Some(ah_rest_api_contract::DecisionKind::Policy)
    );
    assert_eq!(
        eur.decision.as_ref().and_then(|d| d.policy.as_ref()).map(|p| p.key.as_str()),
        Some("accept_offer")
    );
}

/// A write after which a spend capability resolves to unattended without a
/// per-step and a period cap on the entry that makes it so is refused, by any
/// key (APR-AREQ9).
#[tokio::test]
async fn unattended_spend_needs_per_step_and_period_caps() {
    let mut log = FailureLog::new("approval-requests", "unattended-spend-needs-caps");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let per_step_only = serde_json::json!({ "maxPerStepMinor": 100, "currency": "EUR" });
    let period_only = serde_json::json!({ "periodCap": { "maxMinor": 500, "windowSeconds": 86400 }, "currency": "EUR" });
    for (key, limits) in [
        ("pay", serde_json::Value::Null),
        ("pay", per_step_only),
        ("pay", period_only),
        ("class:spend", serde_json::Value::Null),
        ("bundle:spend.approve", serde_json::Value::Null),
        ("*", serde_json::Value::Null),
    ] {
        let mut entry = serde_json::json!({ "effect": "unattended" });
        if !limits.is_null() {
            entry["limits"] = limits.clone();
        }
        let refused = harness
            .put_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { key: entry } }),
                None,
            )
            .await
            .expect_err("unattended spend without both caps");
        log.record(format_args!("{key} {limits}: {refused:?}"));
        assert!(
            matches!(refused, ServerError::BadRequest(ref why) if why.contains("spend") && why.contains(&format!("'{key}'"))),
            "{key}: {refused:?}"
        );
    }
    let refused = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "preset": "unattended-all" }),
            None,
        )
        .await
        .expect_err("unattended-all without spend caps");
    assert!(
        matches!(refused, ServerError::BadRequest(ref why) if why.contains("unattended-all")),
        "{refused:?}"
    );
    let unchanged = harness.workspace_policy_of(None).await;
    assert_eq!(unchanged.revision, 0, "nothing was written");
    assert!(unchanged.policy.effects.is_empty());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "preset": "unattended-all",
                "effects": { "class:spend": { "effect": "unattended", "limits": spend_caps(10_000, 50_000, "EUR") } }
            }),
            None,
        )
        .await
        .expect("unattended-all with both caps on the spend class");
    // An unattended entry of another class with no limits is accepted.
    harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "unattended" } } }),
            None,
        )
        .await
        .expect("an uncapped unattended message entry");
}

/// After a loosening, the WebUI's action settles exactly the pending requests
/// the new policy would settle, each as the admin's own approval; one the
/// admin's grants do not cover stays pending (APR-AREQ10).
#[tokio::test]
async fn settle_pending_after_loosening_records_admin_approvals() {
    let mut log = FailureLog::new("approval-requests", "settle-pending-after-loosening");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    // The admin may change the policy and approve messages, not spend.
    harness.person_holds(&[
        RequestCategory::PublicationApprove,
        RequestCategory::OrgChange,
    ]);
    let session = harness.session().await;
    let message = harness
        .raise_in(
            &session,
            "publication.approve",
            message_step(None, "seller-a@example.test", "A quote, please."),
        )
        .await
        .expect("a message");
    let captcha = harness
        .raise_in(
            &session,
            "publication.approve",
            captcha_step("shop.example.test"),
        )
        .await
        .expect("a captcha");
    let offer = harness
        .raise_in(
            &session,
            "spend.approve",
            offer_step("seller-a@example.test", 5_000, "USD"),
        )
        .await
        .expect("an offer");
    let unselected = harness
        .raise_in(
            &session,
            "publication.approve",
            message_step(None, "seller-b@example.test", "Another one."),
        )
        .await
        .expect("a message the admin leaves pending");
    let sign = harness
        .raise_in(
            &session,
            "legal.approve",
            ApprovalStep {
                kind: ApprovalStepKind::Contract,
                summary: "Sign the lease".to_string(),
                ..captcha_step("shop.example.test")
            },
        )
        .await
        .expect("a contract");
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "effects": {
                    "class:outward": { "effect": "unattended", "cancelWindowSeconds": 0 },
                    "accept_offer": { "effect": "unattended", "limits": spend_caps(100_000, 500_000, "USD"), "cancelWindowSeconds": 0 }
                }
            }),
            None,
        )
        .await
        .expect("loosen the policy");
    // The loosening settled nothing already pending.
    for id in [&message.id, &captcha.id, &offer.id, &sign.id] {
        let request = harness.request(id).await;
        assert_eq!(request.status, LoginStatus::Pending, "{request:?}");
        assert!(request.decision.is_none() && request.pending_policy.is_none());
    }
    // An agent's credential sees and settles nothing, and previews nothing.
    let agent = Caller::Agent(AGENT_TASK);
    for refused in [
        harness.pending_settlements_as(&agent, None).await.expect_err("an agent lists"),
        harness
            .pending_settlements_as(&agent, Some(vec![message.id.clone()]))
            .await
            .expect_err("an agent settles"),
    ] {
        assert!(matches!(refused, ServerError::Forbidden(_)), "{refused:?}");
    }
    let preview = Box::pin(
        ah_rest_server::handlers::capability_policy::preview_capability_policy(
            Extension(harness.tenant.clone()),
            Extension(agent.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            agent.sdk(),
            State(harness.state.clone()),
            Path("workspace".to_string()),
            Query(Default::default()),
            harness.headers(&agent),
            Json(serde_json::json!({ "effects": { "sign": { "effect": "unattended" } } })),
        ),
    )
    .await
    .expect_err("an agent previews");
    assert!(matches!(preview, ServerError::Forbidden(_)), "{preview:?}");
    assert_eq!(
        harness.request(&message.id).await.status,
        LoginStatus::Pending
    );

    let listed = harness.pending_settlements(None).await.expect("list");
    log.record(format_args!("listed: {listed:?}"));
    let ids: BTreeSet<&str> = listed.items.iter().map(|item| item.request_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            message.id.as_str(),
            captcha.id.as_str(),
            offer.id.as_str(),
            unselected.id.as_str()
        ]
        .into_iter()
        .collect(),
        "the contract is not one the policy would settle"
    );
    assert!(
        listed
            .items
            .iter()
            .find(|item| item.request_id == offer.id)
            .is_some_and(|item| !item.approvable)
    );
    let prompts = harness.presence.prompts();
    // Only what the admin selects is settled.
    let settled = harness
        .pending_settlements(Some(vec![
            message.id.clone(),
            captcha.id.clone(),
            offer.id.clone(),
        ]))
        .await
        .expect("settle");
    log.record(format_args!("settled: {settled:?}"));
    assert_eq!(
        settled.settled.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        [message.id.as_str(), captcha.id.as_str()].into_iter().collect()
    );
    assert_eq!(
        harness.presence.prompts(),
        prompts + 2,
        "the person confirmed each approval"
    );
    for id in [&message.id, &captcha.id] {
        let request = harness.request(id).await;
        assert_eq!(request.status, LoginStatus::Completed);
        let decision = request.decision.as_ref().expect("decided");
        assert_eq!(
            decision.settled_by(),
            ah_rest_api_contract::DecisionKind::Person
        );
        assert_eq!(decision.decided_by, "operator");
        assert_eq!(request.settled_by.as_deref(), Some("person"));
    }
    for id in [&offer.id, &sign.id, &unselected.id] {
        assert_eq!(harness.request(id).await.status, LoginStatus::Pending);
    }
}

/// Under `standard` with no entries, every step capability resolves to
/// approval and a step waits for a person or a grant, as before the policy
/// layer (APR-AREQ8).
#[tokio::test]
async fn standard_preset_keeps_todays_behaviour() {
    let mut log = FailureLog::new("approval-requests", "standard-keeps-behaviour");
    let harness = Harness::new().await;
    let summaries = harness.capabilities_of("default").await;
    log.record(format_args!("{summaries:?}"));
    // The registry also holds the connector capabilities: every top-level
    // one, and the connector and tool capabilities the served connectors
    // derive beneath it (`policy_routes_accept_connector_capability_keys`
    // checks their effects); this test is about the step capabilities.
    // Derived independently of the server: the step capabilities with the
    // sets of the connectors the served store lists, built here.
    let served = ah_rest_server::handlers::connector_catalog::served_extension_store();
    let connectors = served
        .layered()
        .list_by_category(ah_extensions::SAAS_CONNECTOR_CATEGORY)
        .entries;
    let expected = ah_extensions::connector_capability::capability_set_registry(
        connectors.iter().map(|entry| &entry.manifest),
    )
    .expect("the registry of the served connectors");
    assert_eq!(summaries.len(), expected.entries().count());
    assert!(
        summaries.len()
            > Capability::ALL.len()
                + ah_extensions::connector_capability::CONNECTOR_CAPABILITIES.len(),
        "the connector and tool capabilities are listed too"
    );
    for top in ah_extensions::connector_capability::CONNECTOR_CAPABILITIES {
        assert!(
            summaries.iter().any(|summary| summary.entry.name == top.name),
            "{} is listed",
            top.name
        );
    }
    let steps: Vec<_> = summaries
        .iter()
        .filter(|summary| Capability::ALL.iter().any(|step| step.name() == summary.entry.name))
        .collect();
    assert_eq!(steps.len(), Capability::ALL.len());
    for summary in steps {
        assert_eq!(summary.effects.len(), 1);
        assert_eq!(
            summary.effects[0].session.effect,
            ah_rest_api_contract::Effect::Approval
        );
        assert_eq!(
            summary.effects[0].session.source,
            ah_rest_api_contract::EffectSource::Default
        );
    }
    let session = harness.session().await;
    let waiting = harness
        .raise_in(
            &session,
            "publication.approve",
            message_step(None, "seller-a@example.test", "Hello."),
        )
        .await
        .expect("a message");
    assert_eq!(waiting.status, LoginStatus::Pending);
    assert!(waiting.pending_policy.is_none() && waiting.decision.is_none());
    assert!(!audit_events(&waiting).contains(&ApprovalAuditEvent::LimitExceeded));
}

/// approve-all and unattended-all span the range; denied refuses even with a
/// grant (APR-AREQ7, APR-AREQ8, APR-AREQ9).
#[tokio::test]
async fn approve_all_and_unattended_all_span_the_range() {
    let mut log = FailureLog::new("approval-requests", "presets-span-the-range");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "preset": "approve-all",
                "ceiling": [ { "capability": "solve_captcha", "limits": { "sites": ["shop.example.test"] } } ],
                "templates": { "intro-quote": { "body": "Dear {{seller}}, we would like a quote for {{item}}." } }
            }),
            None,
        )
        .await
        .expect("approve-all");
    let session = harness.session().await;
    let waits = harness
        .raise_in(
            &session,
            "publication.approve",
            captcha_step("shop.example.test"),
        )
        .await
        .expect("a captcha with no grant");
    assert_eq!(waits.status, LoginStatus::Pending, "{waits:?}");
    let granted = harness
        .grant_specs(
            &session,
            vec![spec(
                Capability::SolveCaptcha,
                CapabilityLimits {
                    sites: names(&["shop.example.test"]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("grant captchas");
    let covered = harness
        .raise_in(
            &session,
            "publication.approve",
            captcha_step("shop.example.test"),
        )
        .await
        .expect("a captcha a grant covers");
    assert_eq!(covered.status, LoginStatus::Completed, "{covered:?}");
    assert_eq!(
        decision_kind(&covered),
        Some(ah_rest_api_contract::DecisionKind::Grant)
    );
    assert_eq!(
        covered.settled_by.as_deref(),
        Some(format!("grant:{}", granted.items[0].id).as_str())
    );

    // unattended-all: a message from an approved template is settled by the
    // policy, announced, and runs when its window ends.
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "preset": "unattended-all",
                "effects": { "class:spend": { "effect": "unattended", "limits": spend_caps(10_000, 50_000, "EUR") } }
            }),
            None,
        )
        .await
        .expect("unattended-all");
    let message = harness
        .raise_in(
            &session,
            "publication.approve",
            template_step("intro-quote", "seller-a@example.test"),
        )
        .await
        .expect("a message from a template");
    log.record(format_args!("message: {message:?}"));
    assert_eq!(message.status, LoginStatus::Pending);
    let pending = message.pending_policy.clone().expect("announced, in its cancel window");
    assert_eq!(pending.settlement.key, "preset:unattended-all:*");
    assert!(audit_events(&message).contains(&ApprovalAuditEvent::PolicySettled));
    assert!(
        harness.sweep(1).await.contains(&message.id),
        "the window ran out"
    );
    let ran = harness.request(&message.id).await;
    assert_eq!(ran.status, LoginStatus::Completed);
    assert_eq!(
        decision_kind(&ran),
        Some(ah_rest_api_contract::DecisionKind::Policy)
    );
    let settlement = ran
        .decision
        .as_ref()
        .and_then(|d| d.policy.clone())
        .expect("the entry that settled it");
    assert_eq!(settlement.effect, ah_rest_api_contract::Effect::Unattended);
    assert!(
        ran.settled_by.as_deref().is_some_and(|by| by.starts_with("policy:")),
        "{ran:?}"
    );

    // denied refuses with 403 capability-denied and raises nothing, even with
    // a grant.
    harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "solve_captcha": { "effect": "denied" } } }),
            None,
        )
        .await
        .expect("deny captchas");
    let before = harness.count_requests().await;
    let refused = harness
        .raise_in(
            &session,
            "publication.approve",
            captcha_step("shop.example.test"),
        )
        .await
        .expect_err("denied");
    log.record(format_args!("denied: {refused:?}"));
    assert!(
        matches!(refused, ServerError::CapabilityDenied(ref why) if why.contains("solve_captcha") && why.contains("solve_captcha)")),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_problem().problem_type,
        "https://docs.example.com/errors/capability-denied"
    );
    assert_eq!(
        harness.count_requests().await,
        before,
        "no request was raised"
    );
}

/// An unattended entry with caps settles only within them, counting its uses
/// across the workspace's sessions; a cancelled use is given back (APR-AREQ9).
#[tokio::test]
async fn unattended_entry_covers_only_within_its_limits() {
    let mut log = FailureLog::new("approval-requests", "unattended-within-limits");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "effects": { "accept_offer": { "effect": "unattended", "limits": spend_caps(10_000, 15_000, "EUR"), "cancelWindowSeconds": 600 } }
            }),
            None,
        )
        .await
        .expect("an unattended offer entry");
    let first = harness.session().await;
    let second = harness.session().await;
    let offer = |amount| offer_step("seller-a@example.test", amount, "EUR");
    let a = harness.raise_in(&first, "spend.approve", offer(8_000)).await.expect("80");
    let b = harness.raise_in(&second, "spend.approve", offer(6_000)).await.expect("60");
    for settled in [&a, &b] {
        assert!(
            settled.pending_policy.is_some(),
            "settled in its window: {settled:?}"
        );
    }
    // 80 + 60 + 20 is over the period cap of 150, counted across both
    // sessions: a person decides.
    let over = harness.raise_in(&first, "spend.approve", offer(2_000)).await.expect("20");
    log.record(format_args!("over: {over:?}"));
    assert!(over.pending_policy.is_none() && over.decision.is_none());
    assert!(
        over.audit.iter().any(|entry| entry.event == ApprovalAuditEvent::LimitExceeded
            && entry
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("limit_exceeded") && d.contains("period cap"))),
        "{over:?}"
    );
    // Over the per-step cap: a person decides.
    let big = harness.raise_in(&second, "spend.approve", offer(12_000)).await.expect("120");
    assert!(big.pending_policy.is_none());
    // A cancelled use is given back.
    harness
        .withdraw(&Caller::Person("operator"), &b.id)
        .await
        .expect("cancel in the window");
    let cancelled = harness.request(&b.id).await;
    assert!(
        cancelled.audit.iter().any(|entry| entry
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("cancelled in the cancel window"))),
        "{cancelled:?}"
    );
    let again = harness
        .raise_in(&second, "spend.approve", offer(6_000))
        .await
        .expect("60 again");
    assert!(
        again.pending_policy.is_some(),
        "the cancelled use was given back: {again:?}"
    );
}

/// A tightening applies to a settled step not yet run; a loosening settles
/// nothing already pending (APR-AREQ10).
#[tokio::test]
async fn tightening_returns_a_settled_step_to_a_person() {
    let mut log = FailureLog::new("approval-requests", "tightening-returns-to-person");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "unattended", "cancelWindowSeconds": 600 } } }),
            None,
        )
        .await
        .expect("unattended messages");
    let session = harness.session().await;
    let first = harness
        .raise_in(
            &session,
            "publication.approve",
            message_step(None, "seller-a@example.test", "Hello."),
        )
        .await
        .expect("a message");
    assert!(first.pending_policy.is_some());
    // The admin changes it to approval during the window.
    harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "approval" } } }),
            None,
        )
        .await
        .expect("tighten");
    harness.sweep(1).await;
    let returned = harness.request(&first.id).await;
    log.record(format_args!("returned: {returned:?}"));
    assert_eq!(returned.status, LoginStatus::Pending);
    assert!(
        returned.pending_policy.is_none() && returned.decision.is_none(),
        "nothing ran"
    );
    assert!(audit_events(&returned).contains(&ApprovalAuditEvent::ReturnedToPerson));

    // Changed to denied, a settled step is rejected with the revision.
    let loosened = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "unattended", "cancelWindowSeconds": 600 } } }),
            None,
        )
        .await
        .expect("loosen again");
    // The loosening did not settle the request already pending.
    let still = harness.request(&first.id).await;
    assert_eq!(still.status, LoginStatus::Pending);
    assert!(still.pending_policy.is_none() && still.decision.is_none());
    let second = harness
        .raise_in(
            &session,
            "publication.approve",
            message_step(None, "seller-b@example.test", "Hello."),
        )
        .await
        .expect("another message");
    assert!(second.pending_policy.is_some());
    let denied = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "denied" } } }),
            None,
        )
        .await
        .expect("deny");
    assert_eq!(denied.revision, loosened.revision + 1);
    for id in [&first.id, &second.id] {
        let rejected = harness.request(id).await;
        log.record(format_args!("rejected: {rejected:?}"));
        assert_eq!(rejected.status, LoginStatus::Completed);
        let decision = rejected.decision.as_ref().expect("decided");
        assert_eq!(decision.outcome, ApprovalOutcome::Rejected);
        assert_eq!(
            decision.reason.as_deref(),
            Some(format!("denied by policy, revision {}", denied.revision).as_str())
        );
        assert!(rejected.pending_policy.is_none(), "nothing ran");
    }
}

/// Only a person with org.change changes a policy; making a spend or binding
/// capability unattended, by any key, needs the person's confirmation of
/// APR-AREQ6; each change is audited with its revisions and effective changes
/// (APR-AREQ10).
#[tokio::test]
async fn only_a_person_loosens_and_spend_needs_the_os_confirmation() {
    let mut log = FailureLog::new("approval-requests", "only-a-person-loosens");
    let harness = Harness::new().await;
    let unattended_message =
        serde_json::json!({ "effects": { "message_new": { "effect": "unattended" } } });
    // An agent's credential cannot.
    let agent = harness
        .put_policy_in(
            &Caller::Agent(AGENT_TASK),
            "workspace",
            None,
            unattended_message.clone(),
            None,
        )
        .await
        .expect_err("an agent");
    assert!(matches!(agent, ServerError::Forbidden(_)), "{agent:?}");
    // A person without org.change cannot.
    harness.person_holds(&approver_grants());
    let no_grant = harness
        .put_policy_in(
            &Caller::Person("operator"),
            "workspace",
            None,
            unattended_message.clone(),
            None,
        )
        .await
        .expect_err("no org.change");
    assert!(
        matches!(no_grant, ServerError::Forbidden(ref why) if why.contains("org.change")),
        "{no_grant:?}"
    );

    // With the UI credential, making message_new unattended asks nothing more.
    harness.person_holds(&admin_grants());
    let admin = Caller::Person("operator");
    let prompts = harness.presence.prompts();
    let changed = harness
        .put_policy_in(&admin, "workspace", None, unattended_message, None)
        .await
        .expect("message_new unattended");
    assert_eq!(
        harness.presence.prompts(),
        prompts,
        "no confirmation for an outward capability"
    );
    let change = changed
        .audit
        .iter()
        .rev()
        .find(|entry| entry.event == ApprovalAuditEvent::PolicyChanged)
        .and_then(|entry| entry.policy_change.clone())
        .expect("a policy_changed entry");
    log.record(format_args!("change: {change:?}"));
    assert_eq!((change.revision_before, change.revision_after), (0, 1));
    assert_eq!(change.entries.len(), 1);
    assert_eq!(change.entries[0].key, "message_new");
    assert!(
        change.effective.iter().any(|effect| effect.capability == "message_new"
            && effect.after == ah_rest_api_contract::Effect::Unattended)
    );

    // Making pay or sign unattended, by any key, needs the confirmation.
    for key in ["pay", "class:spend", "bundle:spend.approve", "*", "sign"] {
        let mut entry = serde_json::json!({ "effect": "unattended" });
        if key != "sign" {
            entry["limits"] = spend_caps(10_000, 50_000, "EUR");
        }
        let revision = harness.workspace_policy_of(None).await.revision;
        harness.presence.then(ah_user_presence::PresenceOutcome::Declined(
            "the person cancelled".into(),
        ));
        let declined = harness
            .patch_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { key: entry.clone() } }),
                None,
            )
            .await
            .expect_err("declined at the prompt");
        log.record(format_args!("{key}: {declined:?}"));
        assert!(
            matches!(declined, ServerError::Forbidden(ref why) if why.contains("APR-AREQ6")),
            "{key}: {declined:?}"
        );
        assert_eq!(
            harness.workspace_policy_of(None).await.revision,
            revision,
            "{key}: nothing written"
        );
        let prompts = harness.presence.prompts();
        harness
            .patch_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { key: entry } }),
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("{key} confirmed: {error:?}"));
        assert_eq!(
            harness.presence.prompts(),
            prompts + 1,
            "{key}: the person confirmed"
        );
        // Back to approval: a tightening needs no confirmation.
        harness
            .patch_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { key: null } }),
                None,
            )
            .await
            .expect("remove the entry");
    }
    // Where APR-AREQ6 is not met, it is refused.
    harness.presence.set_available(false);
    let unmet = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "pay": { "effect": "unattended", "limits": spend_caps(10_000, 50_000, "EUR") } } }),
            None,
        )
        .await
        .expect_err("APR-AREQ6 is not met");
    assert!(
        matches!(unmet, ServerError::Forbidden(ref why) if why.contains("APR-AREQ6")),
        "{unmet:?}"
    );
}

impl Harness {
    /// A session of [`AGENT_TASK`] that runs in workspace directory `root`.
    async fn session_at(&self, root: &std::path::Path) -> String {
        let session_id = self.session().await;
        let store: &Arc<dyn SessionStore> = &self.state.session_store;
        let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
        internal.session.workspace.mount_path = root.display().to_string();
        store.update_session(&session_id, &internal).await.unwrap();
        session_id
    }
}

/// A workspace's or repository's own configuration file may only make an
/// effect stricter: a looser value is ignored with a warning (APR-AREQ10);
/// the org configuration's `[org.capability_policy.cap]` bounds every
/// workspace (APR-AREQ9).
#[tokio::test]
async fn workspace_files_only_tighten_and_the_org_configuration_caps() {
    let mut log = FailureLog::new("approval-requests", "workspace-files-and-org-config-cap");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "message_new": { "effect": "unattended", "cancelWindowSeconds": 0 } } }),
            None,
        )
        .await
        .expect("unattended messages");
    let root = tempfile::tempdir().expect("a workspace directory");
    std::fs::create_dir_all(root.path().join(".agents")).expect("config dir");
    std::fs::write(
        root.path().join(".agents/config.toml"),
        "[capability_policy.effects]\npay = { effect = \"unattended\" }\nsolve_captcha = { effect = \"denied\" }\n",
    )
    .expect("write the workspace file");
    let session = harness.session_at(root.path()).await;
    let effective = harness
        .session_policy_as(Caller::Person("operator").principal(), None, &session)
        .await
        .expect("the effective policy");
    log.record(format_args!("effective: {effective}"));
    let effect_of = |capability: &str| {
        effective["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["capability"] == capability)
            .cloned()
            .unwrap_or_else(|| panic!("{capability}"))
    };
    assert_eq!(
        effect_of("pay")["effect"],
        "approval",
        "the looser file value is ignored"
    );
    assert_eq!(
        effect_of("solve_captcha")["effect"],
        "denied",
        "the stricter one applies"
    );
    assert_eq!(
        effect_of("solve_captcha")["source"]["layer"],
        "workspace-file"
    );
    assert!(
        effective["warnings"]
            .as_array()
            .is_some_and(|w| w.iter().any(|w| w.as_str().is_some_and(|w| w.contains("'pay'")))),
        "{effective}"
    );
    let refused = harness
        .raise_in(
            &session,
            "publication.approve",
            captcha_step("shop.example.test"),
        )
        .await
        .expect_err("denied by the workspace file");
    assert!(
        matches!(refused, ServerError::CapabilityDenied(_)),
        "{refused:?}"
    );

    // The org configuration caps every workspace: messages need a person.
    ah_local_db::ConfigFragmentsStore::new(harness.state.db.pool())
        .upsert_fragment(
            harness.tenant.org_id().as_str(),
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "capability-cap".to_string(),
                document: serde_json::json!({
                    "org": { "capability_policy": { "cap": { "class:outward": { "effect": "approval" } } } }
                }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed the org configuration");
    let other = harness.session().await;
    let capped = harness
        .raise_in(
            &other,
            "publication.approve",
            message_step(None, "seller-a@example.test", "Hello."),
        )
        .await
        .expect("a message");
    log.record(format_args!("capped: {capped:?}"));
    assert_eq!(capped.status, LoginStatus::Pending);
    assert!(
        capped.decision.is_none() && capped.pending_policy.is_none(),
        "the cap holds it for a person"
    );
    let summaries = harness.capabilities_of("default").await;
    let message_new =
        summaries.iter().find(|s| s.entry.name == "message_new").expect("message_new");
    assert_eq!(
        message_new.effects[0].session.source,
        ah_rest_api_contract::EffectSource::Cap {
            layer: "org-config".into(),
            key: "class:outward".into()
        }
    );
}

/// Set the org configuration's `[org.capability_policy.cap]` (a tenant
/// fragment, replaced on every call) to `cap`.
async fn seed_org_configuration_cap(harness: &Harness, cap: serde_json::Value) {
    ah_local_db::ConfigFragmentsStore::new(harness.state.db.pool())
        .upsert_fragment(
            harness.tenant.org_id().as_str(),
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "capability-cap".to_string(),
                document: serde_json::json!({ "org": { "capability_policy": { "cap": cap } } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed the org configuration");
}

/// The tool capability of a Xero read: `ledger.read`'s, for the built-in
/// `xero-accounting` connector's `xero.invoices.list`
/// (`specs/Department-SaaS-Connectors.md` § "Capability sets").
const XERO_READ_CAP: &str = "ledger.read.xero_accounting.xero_invoices_list";
/// Another Xero read, under the same connector capability.
const XERO_CONNECTIONS_CAP: &str = "ledger.read.xero_accounting.xero_connections_list";
/// The tool capability of a QuickBooks read (`write_gated`).
const QUICKBOOKS_READ_CAP: &str = "ledger.read.quickbooks_accounting.quickbooks_accounts_list";
/// The tool capability of a Stripe read of the built-in `stripe-finance`.
const STRIPE_READ_CAP: &str = "payments.read.stripe_finance.stripe_balance_get";

/// The session-context effect and source of `capability`'s operation in
/// `tier` (`None` for a step capability) in a `GET /api/v1/capabilities`
/// listing.
fn listed_effect(
    summaries: &[ah_rest_api_contract::CapabilitySummary],
    capability: &str,
    tier: Option<&str>,
) -> ah_rest_api_contract::ContextEffect {
    summaries
        .iter()
        .find(|summary| summary.entry.name == capability)
        .and_then(|summary| summary.effects.iter().find(|op| op.tier.as_deref() == tier))
        .unwrap_or_else(|| panic!("{capability} in tier {tier:?} is listed"))
        .session
        .clone()
}

/// The org configuration's cap is checked against the server's registry, with
/// the connector entries of the Extensions it serves (APR-AREQ9; Department
/// SaaS Connectors § "The connector entries of the registry"). A cap naming a
/// connector capability is read like any other cap and bounds exactly that
/// capability. A cap with a dotted key the registry does not know cannot be
/// read: like a malformed one it fails closed, so nothing runs unattended,
/// instead of a key that matches nothing silently dropping the rule it was
/// written to keep (APR-AREQ7's keys; `400` for an unknown key on a written
/// policy, REST-Service/API.md).
#[tokio::test]
async fn the_org_configuration_cap_reads_connector_keys_and_fails_closed_on_an_unknown_one() {
    let mut log = FailureLog::new("approval-requests", "org-configuration-cap-connector-keys");
    let harness = Harness::new().await;

    // A connector key: `ledger.read` is capped to a person, the other
    // read-tier reads keep `standard`'s `unattended`. A call's capability is
    // its tool capability, which a cap on its set caps.
    seed_org_configuration_cap(
        &harness,
        serde_json::json!({ "ledger.read": { "effect": "approval" } }),
    )
    .await;
    let summaries = harness.capabilities_of("default").await;
    let ledger = listed_effect(&summaries, XERO_READ_CAP, Some("read_only"));
    let payments = listed_effect(&summaries, STRIPE_READ_CAP, Some("read_only"));
    log.record(format_args!(
        "connector key: ledger.read {ledger:?}; payments.read {payments:?}"
    ));
    assert_eq!(ledger.effect, ah_rest_api_contract::Effect::Approval);
    assert_eq!(
        ledger.source,
        ah_rest_api_contract::EffectSource::Cap {
            layer: "org-config".into(),
            key: "ledger.read".into()
        }
    );
    assert_eq!(
        payments.effect,
        ah_rest_api_contract::Effect::Unattended,
        "a connector key caps only its own capability"
    );

    // An unknown dotted key: the cap cannot be read, and every operation is
    // capped to a person.
    seed_org_configuration_cap(
        &harness,
        serde_json::json!({ "ledger.raed": { "effect": "approval" } }),
    )
    .await;
    let summaries = harness.capabilities_of("default").await;
    let payments = listed_effect(&summaries, STRIPE_READ_CAP, Some("read_only"));
    log.record(format_args!("unknown key: payments.read {payments:?}"));
    assert_eq!(payments.effect, ah_rest_api_contract::Effect::Approval);
    assert_eq!(
        payments.source,
        ah_rest_api_contract::EffectSource::Cap {
            layer: "org-config".into(),
            key: "*".into()
        },
        "the unreadable cap fails closed"
    );
}

/// The captcha cover (`reserve_captcha_cover`, which the daemon's browser
/// host calls) resolves the workspace policy and the caps under the registry
/// it is given, the server's: an org configuration cap naming a connector key
/// leaves a policy-settled solve settled, and one naming an unknown key fails
/// closed, so the solve waits for a grant or a person.
#[tokio::test]
async fn the_captcha_cover_resolves_under_the_servers_registry() {
    use ah_rest_server::handlers::session_capabilities::{CaptchaCover, reserve_captcha_cover};
    let mut log = FailureLog::new("approval-requests", "captcha-cover-server-registry");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let site = "captcha.example.invalid";
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "solve_captcha": {
                "effect": "unattended", "cancelWindowSeconds": 0,
                "limits": { "sites": [site] }
            } } }),
            None,
        )
        .await
        .expect("unattended captcha solves");
    let session = harness.session().await;
    let current = harness.state.capability_registry.current();
    let registry = current.as_ref();
    let db = harness.state.db.as_ref();

    seed_org_configuration_cap(
        &harness,
        serde_json::json!({ "ledger.read": { "effect": "approval" } }),
    )
    .await;
    let cover = reserve_captcha_cover(db, &harness.tenant, registry, &session, site, "a1")
        .await
        .expect("cover");
    log.record(format_args!("connector key cap: {cover:?}"));
    assert!(
        matches!(cover, CaptchaCover::CoveredByPolicy { .. }),
        "{cover:?}"
    );

    seed_org_configuration_cap(
        &harness,
        serde_json::json!({ "ledger.raed": { "effect": "approval" } }),
    )
    .await;
    let cover = reserve_captcha_cover(db, &harness.tenant, registry, &session, site, "a2")
        .await
        .expect("cover");
    log.record(format_args!("unknown key cap: {cover:?}"));
    assert_eq!(cover, CaptchaCover::NotGranted);
}

/// A counterparty is approved when a person approved it (APR-AREQ7, after
/// EML-AREQ2): a person approved a message to it, or put it in a grant's or a
/// policy entry's counterparties. A message the policy or a grant settled on
/// its own approves nothing, and an entry naming another address does not
/// approve this one.
#[tokio::test]
async fn approved_counterparty_is_one_a_person_approved() {
    let mut log = FailureLog::new("approval-requests", "approved-counterparty");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({
                "ceiling": [ ceiling_json("message_new", &[]) ],
                "effects": {
                    "message_approved": { "effect": "unattended", "cancelWindowSeconds": 0 },
                    "message_new": { "effect": "approval" },
                    "sign": { "effect": "approval", "limits": { "counterparties": ["listed@example.test"] } }
                }
            }),
            None,
        )
        .await
        .expect("the policy");
    let session = harness.session().await;
    let other = harness.session().await;
    let message = |to: &str| message_step(None, to, "Hello.");
    let raise = |session: String, to: String| {
        let harness = &harness;
        async move {
            harness
                .raise_in(&session, "publication.approve", message(&to))
                .await
                .expect("raise a message")
        }
    };
    let settled_by_policy = |request: &ApprovalRequest| {
        request.status == LoginStatus::Completed
            && decision_kind(request) == Some(ah_rest_api_contract::DecisionKind::Policy)
    };

    // (i) A person approved a first message to it: the next one is to an
    // approved counterparty.
    let first = raise(session.clone(), "person@example.test".into()).await;
    assert_eq!(
        first.status,
        LoginStatus::Pending,
        "a new counterparty waits: {first:?}"
    );
    harness
        .decide(&admin, &first.id, approve(None))
        .await
        .expect("the person approves");
    let again = raise(session.clone(), "person@example.test".into()).await;
    log.record(format_args!("again: {again:?}"));
    assert!(
        settled_by_policy(&again),
        "message_approved settles it: {again:?}"
    );

    // (ii) On a policy entry's counterparties.
    let listed = raise(session.clone(), "listed@example.test".into()).await;
    assert!(settled_by_policy(&listed), "{listed:?}");
    // ... and on a grant's.
    harness
        .grant_specs(
            &other,
            vec![spec(
                Capability::MessageNew,
                CapabilityLimits {
                    counterparties: names(&["granted@example.test"]),
                    ..limits()
                },
                Some(0),
            )],
        )
        .await
        .expect("a grant naming a counterparty");
    let granted = raise(other.clone(), "granted@example.test".into()).await;
    assert!(settled_by_policy(&granted), "{granted:?}");

    // A message a grant settled on its own approves nothing: the session
    // without that grant still waits for a person.
    harness
        .grant_specs(
            &other,
            vec![spec(Capability::MessageNew, limits(), Some(0))],
        )
        .await
        .expect("an unlimited message grant");
    let by_grant = raise(other.clone(), "unknown@example.test".into()).await;
    assert_eq!(
        decision_kind(&by_grant),
        Some(ah_rest_api_contract::DecisionKind::Grant),
        "{by_grant:?}"
    );
    let still_new = raise(session.clone(), "unknown@example.test".into()).await;
    assert_eq!(still_new.status, LoginStatus::Pending, "{still_new:?}");

    // An entry naming another address does not approve this one.
    let elsewhere = raise(session.clone(), "elsewhere@example.test".into()).await;
    assert_eq!(elsewhere.status, LoginStatus::Pending, "{elsewhere:?}");
}

/// The server registers the connector capabilities
/// (`specs/Department-SaaS-Connectors.md` § "The connector entries of the
/// registry"): the policy routes accept a key naming a connector operation,
/// which a registry of the step capabilities alone refuses, and the
/// capability listing shows the connector entries with their tiers. The
/// connectors are the built-in manifests the server's own Extension store
/// serves; no connector is faked.
#[tokio::test]
async fn policy_routes_accept_connector_capability_keys() {
    let mut log = FailureLog::new("approval-requests", "policy-connector-capability-keys");
    let mut harness = Harness::new().await;
    harness.catalog_workspace(WORKSPACE_A).await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());

    // The server's registry holds them.
    for name in ["cms.draft.create", "ledger.read", "docs.suggest.legal"] {
        assert!(
            harness.state.capability_registry.current().get(name).is_some(),
            "{name}"
        );
    }
    let summaries = harness.capabilities_of(WORKSPACE_A).await;
    // A set's tiers are the union of its members'; its calls' effects are on
    // its tool capabilities, one row per tier each.
    let ledger_read = summaries
        .iter()
        .find(|summary| summary.entry.name == "ledger.read")
        .expect("ledger.read is listed");
    assert_eq!(ledger_read.entry.tiers, ["read_only", "write_gated"]);
    let tiers: Vec<(&str, Option<&str>, ah_rest_api_contract::Effect)> = summaries
        .iter()
        .filter(|summary| {
            [XERO_READ_CAP, QUICKBOOKS_READ_CAP].contains(&summary.entry.name.as_str())
        })
        .flat_map(|summary| {
            summary.effects.iter().map(|row| {
                (
                    summary.entry.name.as_str(),
                    row.tier.as_deref(),
                    row.session.effect,
                )
            })
        })
        .collect();
    log.record(format_args!(
        "ledger.read's reads under standard: {tiers:?}"
    ));
    assert_eq!(
        tiers,
        [
            (
                QUICKBOOKS_READ_CAP,
                Some("write_gated"),
                ah_rest_api_contract::Effect::Approval
            ),
            (
                XERO_READ_CAP,
                Some("read_only"),
                ah_rest_api_contract::Effect::Unattended
            ),
        ]
    );

    let effects = serde_json::json!({
        "cms.draft.create": { "effect": "unattended" },
        "family:ledger": { "effect": "approval" },
        "tier:read_only": { "effect": "unattended" },
    });
    let written = harness
        .put_policy_in(
            &admin,
            "workspace",
            Some(WORKSPACE_A),
            serde_json::json!({ "effects": effects }),
            None,
        )
        .await
        .expect("connector keys are accepted");
    assert_eq!(written.revision, 1);
    for key in ["cms.draft.create", "family:ledger", "tier:read_only"] {
        assert!(written.policy.effects.contains_key(key), "{key}");
    }
    harness
        .patch_policy_in(
            &admin,
            "workspace",
            Some(WORKSPACE_A),
            serde_json::json!({ "effects": { "cms.publish.public": { "effect": "denied" } } }),
            Some(1),
        )
        .await
        .expect("a connector key is accepted by PATCH");

    // A registry of the step capabilities alone refuses the same keys.
    harness.state.capability_registry = Arc::new(ServedCapabilityRegistry::fixed(
        ah_rest_api_contract::CapabilityRegistry::steps(),
    ));
    for (key, why) in [
        ("cms.draft.create", "is not a capability of the registry"),
        ("family:ledger", "no capability is of family 'ledger'"),
    ] {
        let refused = harness
            .put_policy_in(
                &admin,
                "workspace",
                None,
                serde_json::json!({ "effects": { key: { "effect": "approval" } } }),
                None,
            )
            .await
            .expect_err("a steps-only registry refuses a connector key");
        log.record(format_args!("steps only, {key}: {refused:?}"));
        assert!(
            matches!(refused, ServerError::BadRequest(ref message) if message.contains(why)),
            "{key}: {refused:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Capability sets on the server (`specs/Department-SaaS-Connectors.md`
// § "Capability sets: families, connectors and tools", slice 7b): the
// registry the routes read holds every set, and a write settles `admitted`.
// ---------------------------------------------------------------------------

/// `GET /api/v1/capabilities` lists `ledger.read` as a top-level capability
/// whose members are its connector capabilities, each a connector-level
/// capability that is a member of `ledger.read` and holds its tool
/// capabilities, and each tool capability with its level, the set it is a
/// member of and the effects of its calls. With `?workspace=`, a set's entry
/// gives its exclusions and the members it has not admitted. The connectors
/// are the built-in manifests the server's Extension store serves.
#[tokio::test]
async fn the_capability_listing_gives_each_set_its_level_and_members() {
    use ah_rest_api_contract::CapabilityLevel;
    let mut log = FailureLog::new("approval-requests", "capability-listing-sets");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let summaries = harness.capabilities_of("default").await;
    let find = |name: &str| {
        summaries
            .iter()
            .find(|summary| summary.entry.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
            .clone()
    };
    let top = find("ledger.read");
    log.record(format_args!("ledger.read: {top:?}"));
    assert_eq!(top.entry.level, Some(CapabilityLevel::Top));
    assert_eq!(top.entry.member_of, None);
    for member in [
        "ledger.read.xero_accounting",
        "ledger.read.quickbooks_accounting",
    ] {
        assert!(top.entry.members.iter().any(|m| m == member), "{member}");
    }
    assert!(
        top.effects.is_empty(),
        "a top-level capability has no call of its own"
    );
    let connector = find("ledger.read.xero_accounting");
    assert_eq!(connector.entry.level, Some(CapabilityLevel::Connector));
    assert_eq!(connector.entry.member_of.as_deref(), Some("ledger.read"));
    assert!(
        connector.entry.members.iter().any(|m| m == XERO_READ_CAP),
        "{connector:?}"
    );
    let tool = find(XERO_READ_CAP);
    assert_eq!(tool.entry.level, Some(CapabilityLevel::Tool));
    assert_eq!(
        tool.entry.member_of.as_deref(),
        Some("ledger.read.xero_accounting")
    );
    assert_eq!(tool.entry.family, "ledger");
    assert_eq!(
        listed_effect(&summaries, XERO_READ_CAP, Some("read_only")).effect,
        ah_rest_api_contract::Effect::Unattended
    );
    // The wire spelling is the contract's camelCase.
    let wire = serde_json::to_value(&connector).expect("encode");
    assert_eq!(wire["level"], "connector");
    assert_eq!(wire["memberOf"], "ledger.read");

    // A family entry that excludes QuickBooks and admits one Xero read, over
    // a preset under which every step waits for a person.
    harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "preset": "approve-all", "effects": { "ledger.read": {
                "effect": "unattended",
                "exclude": ["ledger.read.quickbooks_accounting"],
                "admitted": [XERO_READ_CAP]
            } } }),
            None,
        )
        .await
        .expect("a set entry");
    let summaries = harness.capabilities_of("default").await;
    let top = summaries
        .iter()
        .find(|summary| summary.entry.name == "ledger.read")
        .expect("listed");
    log.record(format_args!(
        "with the entry: exclude {:?}, not admitted {:?}",
        top.exclude, top.not_admitted
    ));
    assert_eq!(top.exclude, ["ledger.read.quickbooks_accounting"]);
    assert!(top.not_admitted.iter().any(|m| m == XERO_CONNECTIONS_CAP));
    assert!(!top.not_admitted.iter().any(|m| m == XERO_READ_CAP));
    assert!(
        !top.not_admitted
            .iter()
            .any(|m| m.starts_with("ledger.read.quickbooks_accounting")),
        "an excluded member is not listed as not admitted"
    );
    // The admitted read follows the entry; another, not admitted, is not
    // loosened by it and keeps the preset's `approval` (step 3 of "How a
    // set's entry applies").
    let admitted = listed_effect(&summaries, XERO_READ_CAP, Some("read_only"));
    assert_eq!(admitted.effect, ah_rest_api_contract::Effect::Unattended);
    assert_eq!(
        admitted.source,
        ah_rest_api_contract::EffectSource::Entry {
            key: "ledger.read".into()
        }
    );
    assert_eq!(
        listed_effect(&summaries, XERO_CONNECTIONS_CAP, Some("read_only")).effect,
        ah_rest_api_contract::Effect::Approval,
        "a member not admitted is not loosened by its set's entry"
    );
}

/// `admitted` of an entry keyed by a capability set
/// (`specs/Department-SaaS-Connectors.md` § "Capability sets", "Admitted
/// members"; APR-AREQ11): a write that creates the entry without naming it
/// fills it with the set's operations' capabilities; one that names it
/// `null` stores an empty list; a later write that does not name it keeps
/// it, by `PATCH` and by `PUT` alike.
#[tokio::test]
async fn a_write_naming_admitted_null_admits_nothing_a_create_is_filled_and_a_later_write_keeps_it()
{
    let mut log = FailureLog::new("approval-requests", "admitted-on-write");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let registry = harness.state.capability_registry.current();
    let all_reads: Vec<String> = registry.set_operations("ledger.read").into_iter().collect();
    assert!(all_reads.iter().any(|op| op == XERO_READ_CAP));
    let admitted = |policy: &CapabilityPolicy, key: &str| {
        policy
            .policy
            .effects
            .get(key)
            .unwrap_or_else(|| panic!("{key}"))
            .admitted
            .clone()
    };

    let written = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": {
                "ledger.read": { "effect": "unattended" },
                "payments.refund": { "effect": "approval", "admitted": null },
                "family:cms": { "effect": "approval" }
            } }),
            None,
        )
        .await
        .expect("the entries");
    log.record(format_args!("PUT: {:?}", written.policy.effects));
    assert_eq!(admitted(&written, "ledger.read"), Some(all_reads.clone()));
    assert_eq!(admitted(&written, "payments.refund"), Some(Vec::new()));
    assert_eq!(
        admitted(&written, "family:cms"),
        None,
        "a shorthand is no set and takes none"
    );

    let patched = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "ledger.read": { "effect": "approval" } } }),
            Some(written.revision),
        )
        .await
        .expect("a PATCH not naming admitted");
    assert_eq!(admitted(&patched, "ledger.read"), Some(all_reads.clone()));

    let patched = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "ledger.read": { "admitted": null } } }),
            Some(patched.revision),
        )
        .await
        .expect("a PATCH naming admitted null");
    assert_eq!(admitted(&patched, "ledger.read"), Some(Vec::new()));

    let put = harness
        .put_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "ledger.read": { "effect": "unattended" } } }),
            Some(patched.revision),
        )
        .await
        .expect("a PUT not naming admitted");
    log.record(format_args!("PUT again: {:?}", put.policy.effects));
    assert_eq!(
        admitted(&put, "ledger.read"),
        Some(Vec::new()),
        "a write that does not name admitted keeps it, and never refills it"
    );
    assert!(!put.policy.effects.contains_key("payments.refund"));
}

/// An entry kept for a connector that is no longer installed matches nothing
/// and blocks no other write; a write that creates an entry for a connector
/// or tool capability the registry does not hold is refused with `400`
/// naming it (`specs/Department-SaaS-Connectors.md` § "Capability sets",
/// "When the store changes"). The kept entry is the one a policy route left
/// before the connector was removed, written here through the store: the
/// server's registry is built from its Extension store at start, and the
/// built-in connectors cannot be uninstalled from it.
#[tokio::test]
async fn an_entry_kept_for_an_uninstalled_connector_blocks_no_write_and_creating_one_is_refused() {
    let mut log = FailureLog::new("approval-requests", "kept-uninstalled-entry");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let kept = "ledger.read.retired_ledger";
    assert!(harness.state.capability_registry.current().get(kept).is_none());
    let document = ah_rest_api_contract::CapabilityPolicyDocument {
        scope: PolicyScope::Workspace,
        workspace: None,
        revision: 1,
        policy: CapabilityPolicyBody {
            effects: serde_json::from_value(serde_json::json!({
                kept: { "effect": "denied", "admitted": [format!("{kept}.ledger_list")] }
            }))
            .expect("entries"),
            ..Default::default()
        },
        uses: Default::default(),
        audit: Vec::new(),
        admitted_upgraded: true,
    };
    LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant)
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some("operator".to_string()),
            approval: serde_json::to_value(&document).expect("a document"),
            expires_at: None,
        })
        .await
        .expect("the policy record");

    let written = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "payments.read": { "effect": "approval" } } }),
            Some(1),
        )
        .await
        .expect("an unrelated write is not blocked by the kept entry");
    log.record(format_args!("unrelated: {:?}", written.policy.effects));
    assert!(
        written.policy.effects.contains_key(kept),
        "the kept entry stays"
    );
    assert!(written.policy.effects.contains_key("payments.read"));

    let created = "ledger.read.retired_other";
    let refused = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { created: { "effect": "denied" } } }),
            Some(written.revision),
        )
        .await
        .expect_err("creating an entry for an uninstalled connector is refused");
    log.record(format_args!("created: {refused:?}"));
    assert!(
        matches!(refused, ServerError::BadRequest(ref message) if message.contains(created)),
        "{refused:?}"
    );
}

/// A write served on a policy the start's upgrade fill has not reached (it
/// failed there) upgrades it first, in the same write: the entry written
/// before `admitted` existed is filled, a system `policy_changed` entry
/// audits the fill before the person's change, and the policy is stored
/// with the marker, so a later start fills nothing and leaves what the
/// person wrote as it is. The legacy record is written through the store,
/// as a server before capability sets left it.
#[tokio::test]
async fn a_write_on_a_policy_the_upgrade_has_not_reached_upgrades_it_first() {
    let mut log = FailureLog::new("approval-requests", "lazy-upgrade-on-write");
    let harness = Harness::new().await;
    let admin = Caller::Person("operator");
    harness.person_holds(&admin_grants());
    let legacy = ah_rest_api_contract::CapabilityPolicyDocument {
        scope: PolicyScope::Workspace,
        workspace: None,
        revision: 1,
        policy: CapabilityPolicyBody {
            effects: serde_json::from_value(serde_json::json!({
                "ledger.read": { "effect": "unattended" }
            }))
            .expect("entries"),
            ..Default::default()
        },
        uses: Default::default(),
        audit: Vec::new(),
        admitted_upgraded: false,
    };
    LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant)
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some("operator".to_string()),
            approval: serde_json::to_value(&legacy).expect("a document"),
            expires_at: None,
        })
        .await
        .expect("the legacy record");
    let stored = || {
        let harness = &harness;
        async move {
            LoginRequestStore::new(harness.state.db.as_ref(), &harness.tenant)
                .list(&ah_local_db::LoginRequestFilter {
                    kind: Some(RequestKind::CapabilityPolicy),
                    ..Default::default()
                })
                .await
                .expect("records")
                .into_iter()
                .filter_map(|row| row.approval)
                .filter_map(|value| {
                    serde_json::from_value::<ah_rest_api_contract::CapabilityPolicyDocument>(value)
                        .ok()
                })
                .find(|document| document.scope == PolicyScope::Workspace)
                .expect("the workspace policy")
        }
    };
    let reads: Vec<String> = harness
        .state
        .capability_registry
        .current()
        .set_operations("ledger.read")
        .into_iter()
        .collect();

    let written = harness
        .patch_policy_in(
            &admin,
            "workspace",
            None,
            serde_json::json!({ "effects": { "payments.read": { "effect": "approval" } } }),
            Some(1),
        )
        .await
        .expect("a write on the unmarked policy");
    log.record(format_args!("written: {:?}", written.policy.effects));
    assert_eq!(written.revision, 2);
    assert_eq!(
        written.policy.effects["ledger.read"].admitted,
        Some(reads.clone())
    );
    let document = stored().await;
    assert!(document.admitted_upgraded, "the write stores the marker");
    let kinds: Vec<_> =
        document.audit.iter().map(|entry| (entry.event, entry.actor_kind)).collect();
    log.record(format_args!("audit: {:?}", document.audit));
    assert_eq!(
        kinds,
        [
            (
                ApprovalAuditEvent::PolicyChanged,
                ah_rest_api_contract::ApprovalActorKind::System
            ),
            (
                ApprovalAuditEvent::PolicyChanged,
                ah_rest_api_contract::ApprovalActorKind::Person
            ),
        ]
    );

    let report = ah_rest_server::handlers::capability_policy::upgrade_admitted_at_start(
        harness.state.db.as_ref(),
        &harness.state.capability_registry.current(),
    )
    .await
    .expect("a later start's scan");
    assert_eq!(report.filled, 0);
    let after = stored().await;
    assert_eq!(after.revision, 2, "a later start changes nothing");
    assert_eq!(after.audit.len(), 2);
    assert_eq!(after.policy.effects, document.policy.effects);
}
