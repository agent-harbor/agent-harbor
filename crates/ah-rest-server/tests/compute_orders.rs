// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prepared compute orders (FBAL-AREQ9 of `specs/Fleet-Balance/Compute-Remedies.md`
//! § 7; milestone AQ8 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! These drive the real handlers over the real `LoginRequestStore` (a durable
//! SQLite record), the real capability-grant machinery of AQ2 and the real
//! enrollment check ([`verify_orders_on_enrollment`]); only the live-delivery
//! backend (`TaskController`) is a recording double and the grantee resolver
//! the test-support stub, so a caller's grants are what the test says they are.
//! Vendors are `example.test`, prices and machine specifications are invented,
//! and the organization's acquisition document is a generated file.
//!
//! @tag compute-orders
//! @tag integration
//! @spec specs/Fleet-Balance/Compute-Remedies.md

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    AcquisitionKind, AcquisitionRecommendation, ApprovalAuditEvent, ApprovalCompletion,
    ApprovalDecisionRequest, ApprovalListQuery, ApprovalRequest, ApprovalStepKind, ApprovalVerdict,
    Capability, CapabilityGrant, CapabilityGrantQuery, CapabilityLimits, CapabilityPolicyBody,
    CeilingEntry, ComputeOrder, CreateCapabilityGrants, CreateComputeOrder, CreateTaskRequest,
    ExecutorExpectation, GrantSpec, LoginStatus, OutputConfig, RecommendedLine, RepoConfig,
    RepoMode, RuntimeConfig, RuntimeType, SessionStatus, Vendor,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::compute_orders::{ExecutorFacts, verify_orders_on_enrollment};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approvals::{
    decide_approval_request, list_approval_requests, run_granted_step_sweep_at,
};
use ah_rest_server::handlers::capability_policy::put_capability_policy;
use ah_rest_server::handlers::compute_orders::{create_compute_order, get_compute_order};
use ah_rest_server::handlers::session_capabilities::{
    create_capability_grants, list_capability_grants,
};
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

/// A task controller that records what a resumed session is handed.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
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
        prompt: "review".into(),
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

const AGENT_TASK: &str = "task-acq";
const VENDOR: &str = "Vendor One";

/// The organization's acquisition document of these tests: generated, with
/// invented details only.
const ACQUISITION_DOCUMENT: &str = "\
# Compute acquisition (fixture)

Prose that is not read as details.

## Delivery details
- Recipient: Example Receiving Desk
- Address: 1 Example Street, Example City

## Hosting details
- Facility: Example Colo Hall 1
";

struct Harness {
    state: AppState,
    controller: Arc<RecordingController>,
    resolver: Arc<StubGranteeResolver>,
    tenant: TenantContext,
    /// The person's UI credential (the desktop app's token): with the
    /// operating system's confirmation, which the stand-in gives, it is the
    /// person credential a decision needs (APR-AREQ6).
    ui_token: String,
    /// Keeps the generated acquisition document alive.
    _directory: tempfile::TempDir,
}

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
    /// A server whose organization has `document` as its acquisition document
    /// (`None`: it has none).
    async fn with_document(document: Option<&str>) -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let guide = document.map(|text| {
            let path = directory.path().join("compute-acquisition.md");
            std::fs::write(&path, text).expect("write the acquisition document");
            path
        });
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            compute_acquisition_guide: guide,
            ..Default::default()
        };
        let mut state = DefaultServerDependencies::new_read_only(config)
            .await
            .expect("deps")
            .into_state();
        let controller = Arc::new(RecordingController::default());
        state.task_controller = Some(controller.clone());
        let resolver = Arc::new(StubGranteeResolver::with(
            WorkspaceRole::Operator,
            person_authority(&[RequestCategory::SpendApprove]),
        ));
        state.grantee_resolver = resolver.clone();
        // A host where the person confirms every prompt (APR-AREQ6), so these
        // tests decide and grant the payment capability as the person does;
        // `approval_person_credential.rs` covers the refusals.
        state.person_credentials = person_presence::ScriptedPresence::confirming().credentials();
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
            _directory: directory,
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

    async fn new() -> Self {
        Self::with_document(Some(ACQUISITION_DOCUMENT)).await
    }

    fn person_holds(&self, grants: &[RequestCategory]) {
        self.resolver.set_authority(person_authority(grants));
    }

    /// A session of the review agent's task ([`AGENT_TASK`]), persisted the way
    /// a launched task's session is, so the agent's token may raise requests
    /// for it (an agent names only a session of its own task).
    async fn session(&self) -> String {
        let store = &self.state.session_store;
        // The task row exists once; creating it again is a harmless refusal,
        // and a real failure shows when the session is inserted below.
        let _ = ah_local_db::TaskStore::new(self.state.db.pool(), &self.tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(AGENT_TASK.to_string())),
                prompt: "review".to_string(),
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

    /// A session parked on a request, as `Session::await_approval` leaves it.
    async fn parked_session(&self) -> String {
        let session = self.session().await;
        self.set_status(&session, SessionStatus::Paused).await;
        session
    }

    async fn set_status(&self, session_id: &str, status: SessionStatus) {
        let store: &Arc<dyn SessionStore> = &self.state.session_store;
        let mut internal = store.get_session(session_id).await.unwrap().expect("session");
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

    /// The acquisition review's agent raises the order of `recommendation`.
    async fn raise(
        &self,
        recommendation: AcquisitionRecommendation,
        session: Option<&str>,
    ) -> Result<ComputeOrder, ServerError> {
        create_compute_order(
            Extension(self.tenant.clone()),
            Extension(RequestPrincipal::default()),
            Extension(AuthenticatedTenantPrincipal::default()),
            Some(Extension(agent_context(AGENT_TASK))),
            State(self.state.clone()),
            Json(CreateComputeOrder {
                recommendation,
                expires_at: in_hours(48),
                session_id: session.map(str::to_string),
                task_id: None,
            }),
        )
        .await
        .map(|json| json.0)
    }

    async fn order(&self, caller: &Caller, id: &str) -> ComputeOrder {
        get_compute_order(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
        )
        .await
        .expect("get the order")
        .0
    }

    async fn decide(
        &self,
        caller: &Caller,
        id: &str,
        verdict: ApprovalVerdict,
    ) -> Result<ApprovalRequest, ServerError> {
        decide_approval_request(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            self.headers(caller),
            Json(ApprovalDecisionRequest {
                decision: verdict,
                edited_text: None,
                reason: (verdict == ApprovalVerdict::Reject).then(|| "too dear".to_string()),
            }),
        )
        .await
        .map(|json| json.0)
    }

    async fn all_requests(&self) -> Vec<ApprovalRequest> {
        list_approval_requests(
            Extension(self.tenant.clone()),
            Extension(RequestPrincipal::default()),
            Extension(AuthenticatedTenantPrincipal::default()),
            Some(Extension(agent_context(AGENT_TASK))),
            State(self.state.clone()),
            Query(ApprovalListQuery {
                status: None,
                session_id: None,
            }),
        )
        .await
        .expect("list")
        .0
        .items
    }

    /// An executor connects; the gateway reports it.
    async fn enrolls(&self, facts: &ExecutorFacts) -> Vec<String> {
        verify_orders_on_enrollment(self.state.db.as_ref(), &self.tenant, facts)
            .await
            .expect("check the enrollment")
    }

    /// The operator lets sessions pay up to `per_step_minor` to [`VENDOR`].
    async fn operator_ceiling_for_payments(&self, per_step_minor: u64) {
        self.operator_ceiling(&[Capability::Pay], per_step_minor).await;
    }

    /// The operator lets sessions be granted each of `capabilities`, up to
    /// `per_step_minor` with [`VENDOR`].
    async fn operator_ceiling(&self, capabilities: &[Capability], per_step_minor: u64) {
        self.person_holds(&[
            RequestCategory::OrgChange,
            RequestCategory::SpendApprove,
            RequestCategory::LegalApprove,
        ]);
        let _policy = put_capability_policy(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Path("workspace".to_string()),
            axum::extract::Query(Default::default()),
            self.headers(&Caller::Person("operator")),
            Json(ah_rest_api_contract::CapabilityPolicyUpdate::from(
                CapabilityPolicyBody {
                    ceiling: capabilities
                        .iter()
                        .map(|capability| CeilingEntry {
                            capability: *capability,
                            limits: payment_limits(per_step_minor),
                            min_cancel_window_seconds: None,
                            max_duration_seconds: None,
                        })
                        .collect(),
                    ..Default::default()
                },
            )),
        )
        .await
        .expect("set the workspace ceiling");
    }

    /// The operator grants `session` the payment capability.
    async fn grant_payment(&self, session: &str, per_step_minor: u64) {
        self.grant(session, &[(Capability::Pay, 0)], per_step_minor).await;
    }

    /// The operator grants `session` each capability of `grants` with its
    /// cancel window in seconds, up to `per_step_minor` with [`VENDOR`].
    async fn grant(&self, session: &str, grants: &[(Capability, u64)], per_step_minor: u64) {
        self.person_holds(&[RequestCategory::SpendApprove, RequestCategory::LegalApprove]);
        let _grants = create_capability_grants(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            self.headers(&Caller::Person("operator")),
            Json(CreateCapabilityGrants {
                session_id: session.to_string(),
                profile: None,
                grants: grants
                    .iter()
                    .map(|(capability, window)| GrantSpec {
                        capability: *capability,
                        limits: payment_limits(per_step_minor),
                        cancel_window_seconds: Some(*window),
                        expires_at: None,
                        duration_seconds: Some(3600),
                        deny: false,
                    })
                    .collect(),
            }),
        )
        .await
        .expect("grant the capabilities");
    }

    /// The grants of `session`, as the person sees them where they revoke one.
    async fn grants_of(&self, session: &str) -> Vec<CapabilityGrant> {
        list_capability_grants(
            Extension(self.tenant.clone()),
            Extension(Caller::Person("operator").principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Query(CapabilityGrantQuery {
                session_id: Some(session.to_string()),
                status: None,
            }),
        )
        .await
        .expect("list the session's grants")
        .0
        .items
    }
}

fn payment_limits(per_step_minor: u64) -> CapabilityLimits {
    CapabilityLimits {
        max_per_step_minor: Some(per_step_minor),
        currency: Some("EUR".into()),
        counterparties: vec![VENDOR.to_string()],
        ..Default::default()
    }
}

enum Caller {
    Person(&'static str),
    Agent(&'static str),
}

impl Caller {
    fn principal(&self) -> RequestPrincipal {
        match self {
            Caller::Person(sub) => RequestPrincipal(Some(Claims {
                sub: sub.to_string(),
                exp: usize::MAX,
                iss: None,
                aud: None,
                org_id: None,
                project_id: None,
                roles: Vec::new(),
                active_team_id: None,
            })),
            Caller::Agent(_) => RequestPrincipal::default(),
        }
    }

    fn sdk(&self) -> Option<Extension<SdkAuthContext>> {
        match self {
            Caller::Agent(task) => Some(Extension(agent_context(task))),
            Caller::Person(_) => None,
        }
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

fn in_hours(hours: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(hours))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A date a few days back, in the form a price's date takes.
fn days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

/// The machine the fixture review recommends: invented, 64 cores, 256 GiB.
fn machine() -> ExecutorExpectation {
    ExecutorExpectation {
        os: Some("linux".into()),
        arch: Some("x86_64".into()),
        min_cpu_cores: Some(64),
        min_memory_gib: Some(256),
    }
}

/// A fixture review recommending `kind`: two machines and their rails, from
/// one `example.test` vendor, at invented prices.
fn recommendation(kind: AcquisitionKind, machines: u32) -> AcquisitionRecommendation {
    AcquisitionRecommendation {
        review_id: "review-2026-w46".into(),
        kind,
        vendor: Vendor {
            name: VENDOR.into(),
            site: "shop.vendor-one.example.test".into(),
        },
        currency: "EUR".into(),
        lines: vec![
            RecommendedLine {
                description: "Server X, 64 cores, 256 GiB, 2 TB NVMe".into(),
                quantity: machines,
                unit_price_minor: 400_000,
                price_source: "listing https://shop.vendor-one.example.test/server-x".into(),
                price_as_of: days_ago(3),
                expect: Some(machine()),
            },
            RecommendedLine {
                description: "Rack rails".into(),
                quantity: machines,
                unit_price_minor: 5_000,
                price_source: "quote Q-100 from Vendor One".into(),
                price_as_of: days_ago(3),
                expect: None,
            },
        ],
        contract: false,
        checkout_url: None,
        payment_method: None,
        confirmation_url: None,
    }
}

/// What the gateway knows of an executor that has just connected: what it
/// reported, and when the organization first issued it an SVID (`None`: it
/// never did, as far as the issuance store knows).
fn executor(
    id: &str,
    cores: u32,
    memory_gib: u32,
    enrolled_at: Option<chrono::DateTime<chrono::Utc>>,
) -> ExecutorFacts {
    ExecutorFacts {
        executor_id: id.to_string(),
        os: Some("linux".into()),
        arch: Some("x86_64".into()),
        cpu_cores: Some(cores),
        memory_mib: Some(u64::from(memory_gib) * 1024),
        enrolled_at,
    }
}

/// Enrolled now: after every approval made so far in the test.
fn just_enrolled() -> Option<chrono::DateTime<chrono::Utc>> {
    Some(chrono::Utc::now())
}

/// Enrolled `minutes` ago.
fn enrolled_minutes_ago(minutes: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    Some(chrono::Utc::now() - chrono::Duration::minutes(minutes))
}

// ---------------------------------------------------------------------------
// The two milestone tests

/// A fixture review recommending a purchase yields one approval request with
/// the order lines and `spend.approve`; a session without the payment
/// capability cannot complete it, and one that holds the capability completes
/// it only within its caps.
#[tokio::test]
async fn compute_acquire_recommendation_raises_prepared_order() {
    let mut log = FailureLog::new("compute-orders", "raises-prepared-order");
    let harness = Harness::new().await;
    let session = harness.parked_session().await;

    let raised = harness
        .raise(recommendation(AcquisitionKind::Buy, 2), Some(&session))
        .await
        .expect("raise the order");
    log.record(format_args!("raised={raised:?}"));

    // One approval request, needing spend.approve alone, carrying the order.
    let all = harness.all_requests().await;
    assert_eq!(all.len(), 1, "one recommendation, one approval request");
    let request = &raised.request;
    assert_eq!(request.status, LoginStatus::Pending);
    assert_eq!(request.category, "spend.approve");
    assert_eq!(request.step.kind, ApprovalStepKind::Payment);
    assert_eq!(request.step.counterparty.as_deref(), Some(VENDOR));
    assert_eq!(
        request.step.site.as_deref(),
        Some("shop.vendor-one.example.test")
    );
    assert_eq!(request.step.amount_minor, Some(2 * 400_000 + 2 * 5_000));
    assert_eq!(request.step.currency.as_deref(), Some("EUR"));
    assert!(request.expires_at.is_some(), "the order expires");
    assert_eq!(raised.order.requires, vec!["spend.approve"]);

    // The lines, each price with its source and date, and the delivery details
    // of the organization's document are what the person is asked to approve.
    let order = &raised.order;
    assert_eq!(order.lines.len(), 2);
    assert_eq!(order.lines[0].quantity, 2);
    assert_eq!(order.lines[0].unit_price_minor, 400_000);
    assert_eq!(order.lines[0].price_as_of, days_ago(3));
    assert!(order.lines[0].price_source.contains("shop.vendor-one.example.test"));
    assert_eq!(order.total_minor, 810_000);
    let details: Vec<String> = request
        .step
        .details
        .iter()
        .map(|d| format!("{}={}", d.label, d.value))
        .collect();
    let shown = details.join("\n");
    assert!(shown.contains("Server X, 64 cores"), "{shown}");
    assert!(
        shown.contains("quote Q-100"),
        "the price source is shown: {shown}"
    );
    assert!(
        shown.contains(&days_ago(3)),
        "the price date is shown: {shown}"
    );
    assert!(
        shown.contains("delivery: Address=1 Example Street, Example City"),
        "the delivery details come from the document: {shown}"
    );
    assert_eq!(order.document, "compute-acquisition.md");
    assert!(
        order.hosting.is_empty(),
        "a purchase carries delivery details, not hosting"
    );
    assert!(
        request
            .evidence
            .iter()
            .any(|e| e.kind == "price"
                && e.reference.as_deref().is_some_and(|r| r.contains("Q-100"))),
        "each price's source is evidence"
    );

    // The session is parked until a person answers.
    assert_eq!(harness.status_of(&session).await, SessionStatus::Paused);

    // A session without the payment capability cannot complete it: its agent
    // is refused, and so is a person without spend.approve; the request stays
    // pending and nothing resumes.
    let by_agent = harness
        .decide(
            &Caller::Agent(AGENT_TASK),
            &request.id,
            ApprovalVerdict::Approve,
        )
        .await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );
    harness.person_holds(&[RequestCategory::PublicationApprove]);
    let by_wrong_person = harness
        .decide(
            &Caller::Person("person-1"),
            &request.id,
            ApprovalVerdict::Approve,
        )
        .await;
    assert!(
        matches!(by_wrong_person, Err(ServerError::Forbidden(_))),
        "a person without spend.approve cannot complete it: {by_wrong_person:?}"
    );
    let after = harness.order(&Caller::Agent(AGENT_TASK), &request.id).await;
    assert_eq!(after.request.status, LoginStatus::Pending);
    assert!(after.request.decision.is_none() && after.request.covered_by.is_none());
    assert!(
        after
            .request
            .audit
            .iter()
            .filter(|e| e.event == ApprovalAuditEvent::Refused)
            .count()
            == 2,
        "both attempts are audited"
    );
    assert_eq!(harness.status_of(&session).await, SessionStatus::Paused);
    assert!(harness.controller.injected.lock().unwrap().is_empty());

    // The same recommendation raised for a session the operator granted the
    // payment capability, within its cap, is completed by the grant at once;
    // over the cap it waits for a person.
    harness.operator_ceiling_for_payments(1_000_000).await;
    let paying = harness.session().await;
    harness.grant_payment(&paying, 1_000_000).await;
    let within = harness
        .raise(recommendation(AcquisitionKind::Buy, 2), Some(&paying))
        .await
        .expect("raise within the cap");
    assert_eq!(within.request.status, LoginStatus::Completed, "{within:?}");
    assert!(
        within.request.covered_by.is_some(),
        "completed on the grant's authority"
    );
    let over = harness
        .raise(recommendation(AcquisitionKind::Buy, 3), Some(&paying))
        .await
        .expect("raise over the cap");
    assert_eq!(over.order.total_minor, 3 * 405_000);
    assert_eq!(
        over.request.status,
        LoginStatus::Pending,
        "over the grant's cap a person decides"
    );

    // A lease needs legal.approve besides spend.approve, and a grant of the
    // payment capability alone does not cover it
    // (`a_lease_with_pay_and_sign_completes_on_the_grants` covers both).
    let lease = harness
        .raise(recommendation(AcquisitionKind::Lease, 2), Some(&paying))
        .await
        .expect("raise a lease");
    assert_eq!(lease.order.requires, vec!["spend.approve", "legal.approve"]);
    assert_eq!(
        lease.request.status,
        LoginStatus::Pending,
        "a lease is not covered by the payment grant alone"
    );
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let spend_only = harness
        .decide(
            &Caller::Person("person-2"),
            &lease.request.id,
            ApprovalVerdict::Approve,
        )
        .await;
    assert!(
        matches!(spend_only, Err(ServerError::Forbidden(_))),
        "spend.approve alone cannot complete a lease: {spend_only:?}"
    );
    harness.person_holds(&[RequestCategory::SpendApprove, RequestCategory::LegalApprove]);
    let both = harness
        .decide(
            &Caller::Person("person-2"),
            &lease.request.id,
            ApprovalVerdict::Approve,
        )
        .await
        .expect("a person holding both completes the lease");
    assert_eq!(both.status, LoginStatus::Completed);
}

/// Without an acquisition document, or with one that lacks the details the
/// order needs, no order is prepared; the agent cannot supply the details.
#[tokio::test]
async fn compute_order_needs_the_organizations_acquisition_document() {
    let without = Harness::with_document(None).await;
    let refused = without.raise(recommendation(AcquisitionKind::Buy, 1), None).await;
    assert!(
        matches!(refused, Err(ServerError::Conflict(_))),
        "{refused:?}"
    );
    assert!(
        without.all_requests().await.is_empty(),
        "nothing was raised"
    );

    let delivery_only =
        Harness::with_document(Some("## Delivery details\n- Recipient: Example Desk\n")).await;
    let colocation = delivery_only.raise(recommendation(AcquisitionKind::Colocate, 1), None).await;
    assert!(
        matches!(&colocation, Err(ServerError::BadRequest(why)) if why.contains("hosting details")),
        "{colocation:?}"
    );
    let purchase = delivery_only
        .raise(recommendation(AcquisitionKind::Buy, 1), None)
        .await
        .expect("the delivery details suffice for a purchase");
    assert_eq!(purchase.order.delivery[0].value, "Example Desk");

    // An order that needs spend.approve alone may complete on its confirmation
    // page, reached from its checkout page; a lease may not, and nothing is
    // raised for it.
    let mut confirmed = recommendation(AcquisitionKind::Buy, 1);
    confirmed.checkout_url = Some("https://shop.vendor-one.example.test/checkout".into());
    confirmed.confirmation_url = Some("https://shop.vendor-one.example.test/thanks".into());
    let raised = delivery_only
        .raise(confirmed.clone(), None)
        .await
        .expect("raise with a confirmation page");
    assert_eq!(
        raised.request.surface.map(|surface| surface.completion),
        Some(ApprovalCompletion::PageUrlStartsWith {
            url: "https://shop.vendor-one.example.test/thanks".into()
        })
    );
    let both = Harness::new().await;
    let mut lease = confirmed;
    lease.kind = AcquisitionKind::Lease;
    let refused = both.raise(lease, None).await;
    assert!(
        matches!(&refused, Err(ServerError::BadRequest(why)) if why.contains("legal.approve")),
        "{refused:?}"
    );
    assert!(both.all_requests().await.is_empty(), "nothing was raised");

    // A price dated in the future is refused.
    let mut future = recommendation(AcquisitionKind::Buy, 1);
    future.lines[0].price_as_of =
        (chrono::Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%d").to_string();
    assert!(matches!(
        delivery_only.raise(future, None).await,
        Err(ServerError::BadRequest(_))
    ));
}

/// The request completes on the person's confirmation and is marked verified
/// when executors matching the order enroll: not before it is completed, not
/// for a machine that does not match, not for one that merely reconnects, and
/// not for a rejected order.
#[tokio::test]
async fn compute_acquire_verified_by_enrollment() {
    let mut log = FailureLog::new("compute-orders", "verified-by-enrollment");
    let harness = Harness::new().await;
    let session = harness.parked_session().await;
    let raised = harness
        .raise(recommendation(AcquisitionKind::Buy, 2), Some(&session))
        .await
        .expect("raise the order");
    let id = raised.request.id.clone();
    assert!(!raised.order.verification.is_verified());

    // A matching machine enrolling before the person completed the order is not
    // evidence that it was bought.
    let early_enrolled = enrolled_minutes_ago(5);
    let early = harness.enrolls(&executor("exec-early", 64, 256, early_enrolled)).await;
    assert!(early.is_empty());
    let unchanged = harness.order(&Caller::Agent(AGENT_TASK), &id).await;
    assert!(
        unchanged.order.verification.matches.is_empty(),
        "{unchanged:?}"
    );

    // The person confirms.
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let decided = harness
        .decide(&Caller::Person("person-1"), &id, ApprovalVerdict::Approve)
        .await
        .expect("the person confirms");
    assert_eq!(decided.status, LoginStatus::Completed);
    assert_eq!(decided.decision.as_ref().unwrap().decided_by, "person-1");
    assert_eq!(harness.status_of(&session).await, SessionStatus::Running);
    assert!(
        !harness
            .order(&Caller::Agent(AGENT_TASK), &id)
            .await
            .order
            .verification
            .is_verified(),
        "completed is not verified: the machines have not enrolled"
    );

    // A machine that is smaller, one the organization enrolled long before the
    // order, the early one reconnecting now that the order is approved, one
    // whose enrollment the issuance store does not know, and one that does not
    // report what the line expects verify nothing.
    // Each is checked on its own: `enrolls` reports only orders that became
    // verified, and one match of the two the order wants verifies nothing.
    let mut silent = executor("exec-silent", 64, 256, just_enrolled());
    silent.memory_mib = None;
    let never_match = [
        (
            executor("exec-small", 16, 64, just_enrolled()),
            "a smaller machine",
        ),
        (
            executor("exec-old", 64, 256, enrolled_minutes_ago(30 * 24 * 60)),
            "a machine enrolled long before the order",
        ),
        (
            executor("exec-early", 64, 256, early_enrolled),
            "a machine enrolled before the approval, reconnecting after it",
        ),
        (
            executor("exec-unknown", 64, 256, None),
            "a machine of unknown enrollment",
        ),
        (silent, "a machine that does not report its memory"),
    ];
    for (machine, what) in &never_match {
        assert!(harness.enrolls(machine).await.is_empty(), "{what}");
        let still = harness.order(&Caller::Agent(AGENT_TASK), &id).await;
        assert!(
            still.order.verification.matches.is_empty(),
            "{what} takes no place: {:?}",
            still.order.verification
        );
    }

    // The first matching machine is recorded; the order wants two.
    assert!(harness.enrolls(&executor("exec-a", 64, 256, just_enrolled())).await.is_empty());
    let half = harness.order(&Caller::Agent(AGENT_TASK), &id).await;
    assert_eq!(half.order.verification.matches.len(), 1);
    assert_eq!(half.order.verification.matches[0].executor_id, "exec-a");
    assert_eq!(half.order.verification.matches[0].line, 0);
    assert!(
        !half.order.verification.is_verified(),
        "one of two machines"
    );

    // The same executor connecting again counts once; a second one verifies.
    assert!(harness.enrolls(&executor("exec-a", 64, 256, just_enrolled())).await.is_empty());
    let verified = harness.enrolls(&executor("exec-b", 128, 512, just_enrolled())).await;
    assert_eq!(verified, vec![id.clone()]);
    let done = harness.order(&Caller::Agent(AGENT_TASK), &id).await;
    log.record(format_args!("done={done:?}"));
    assert!(done.order.verification.is_verified());
    assert_eq!(done.order.verification.matches.len(), 2);
    assert_eq!(done.request.status, LoginStatus::Completed);

    // A verified order takes no further executor, so the next order's machines
    // are not stolen by it and it is not verified twice.
    assert!(harness.enrolls(&executor("exec-c", 64, 256, just_enrolled())).await.is_empty());
    assert_eq!(
        harness
            .order(&Caller::Agent(AGENT_TASK), &id)
            .await
            .order
            .verification
            .matches
            .len(),
        2
    );

    // An executor an earlier order took is not counted for a later order.
    harness.person_holds(&[RequestCategory::SpendApprove]);
    let second = harness.raise(recommendation(AcquisitionKind::Buy, 1), None).await.unwrap();
    harness
        .decide(
            &Caller::Person("person-1"),
            &second.request.id,
            ApprovalVerdict::Approve,
        )
        .await
        .unwrap();
    assert!(
        harness.enrolls(&executor("exec-a", 64, 256, just_enrolled())).await.is_empty(),
        "exec-a was already counted for the first order"
    );
    assert_eq!(
        harness.enrolls(&executor("exec-d", 64, 256, just_enrolled())).await,
        vec![second.request.id.clone()]
    );

    // A rejected order bought nothing: no machine verifies it.
    let rejected = harness.raise(recommendation(AcquisitionKind::Buy, 1), None).await.unwrap();
    harness
        .decide(
            &Caller::Person("person-1"),
            &rejected.request.id,
            ApprovalVerdict::Reject,
        )
        .await
        .unwrap();
    assert!(harness.enrolls(&executor("exec-e", 64, 256, just_enrolled())).await.is_empty());
    let never = harness.order(&Caller::Agent(AGENT_TASK), &rejected.request.id).await;
    assert!(never.order.verification.matches.is_empty());

    // An order a session completed under its payment grant, within its caps,
    // was approved too: a machine enrolled since verifies it.
    harness.operator_ceiling_for_payments(1_000_000).await;
    let paying = harness.session().await;
    harness.grant_payment(&paying, 1_000_000).await;
    let granted = harness
        .raise(recommendation(AcquisitionKind::Buy, 1), Some(&paying))
        .await
        .expect("raise within the grant's cap");
    assert_eq!(granted.request.status, LoginStatus::Completed);
    assert!(granted.request.covered_by.is_some());
    assert_eq!(
        harness.enrolls(&executor("exec-f", 64, 256, just_enrolled())).await,
        vec![granted.request.id.clone()]
    );
}

// ---------------------------------------------------------------------------
// Leases under the session's grants (Fleet-Economics.md: a person completes an
// order or lease unless the operator granted the session payment and, for a
// contract or lease, signing)

/// The per-step cap of the lease tests' grants: above a two-machine lease
/// (810 000), below a three-machine one (1 215 000).
const LEASE_CAP: u64 = 1_000_000;

/// A server whose operator lets sessions pay and sign up to ten times
/// [`LEASE_CAP`] with [`VENDOR`], and a session granted each of `grants`
/// (capability, cancel window, per-step cap).
async fn lease_harness(grants: &[(Capability, u64, u64)]) -> (Harness, String) {
    let harness = Harness::new().await;
    harness
        .operator_ceiling(&[Capability::Pay, Capability::Sign], 10 * LEASE_CAP)
        .await;
    let session = harness.parked_session().await;
    for (capability, window, cap) in grants {
        harness.grant(&session, &[(*capability, *window)], *cap).await;
    }
    (harness, session)
}

/// A session holding both `pay` and `sign`, within their caps and payees,
/// completes a lease on its grants: announced, after the longest of the two
/// cancel windows, recorded as a use of each grant and audited.
#[tokio::test]
async fn a_lease_with_pay_and_sign_completes_on_the_grants() {
    let mut log = FailureLog::new("compute-orders", "lease-pay-and-sign");
    let (harness, session) = lease_harness(&[
        (Capability::Pay, 0, LEASE_CAP),
        (Capability::Sign, 300, LEASE_CAP),
    ])
    .await;

    let lease = harness
        .raise(recommendation(AcquisitionKind::Lease, 2), Some(&session))
        .await
        .expect("raise the lease");
    log.record(format_args!("raised={lease:?}"));
    assert_eq!(lease.order.requires, vec!["spend.approve", "legal.approve"]);

    // The signing grant's window is the longer: the step waits it out,
    // cancellable, before it runs.
    let pending = lease.request.pending_grant.clone().expect("the granted step waits its window");
    assert_eq!(lease.request.status, LoginStatus::Pending);
    assert_eq!(pending.capability, Capability::Pay);
    assert_eq!(pending.also_grant_ids.len(), 1, "{pending:?}");
    let runs_at = chrono::DateTime::parse_from_rfc3339(&pending.runs_at).expect("runsAt");
    let window = runs_at.with_timezone(&chrono::Utc) - chrono::Utc::now();
    assert!(
        window > chrono::Duration::seconds(240),
        "the longer (signing) window applies: {window:?}"
    );
    assert!(
        lease.request.audit.iter().any(|e| e.event == ApprovalAuditEvent::Announced
            && e.detail.as_deref().is_some_and(|d| d.contains("Pay") && d.contains("Sign"))),
        "the announcement names both grants: {:?}",
        lease.request.audit
    );
    assert!(
        run_granted_step_sweep_at(&harness.state, in_minutes(1)).await.is_empty(),
        "nothing runs inside the window"
    );

    let ran = run_granted_step_sweep_at(&harness.state, in_minutes(6)).await;
    assert_eq!(ran, vec![lease.request.id.clone()]);
    let done = harness.order(&Caller::Agent(AGENT_TASK), &lease.request.id).await;
    log.record(format_args!("settled={done:?}"));
    assert_eq!(done.request.status, LoginStatus::Completed);
    let grants = harness.grants_of(&session).await;
    let id_of = |capability: Capability| {
        grants
            .iter()
            .find(|g| g.spec.capability == capability)
            .map(|g| g.id.clone())
            .expect("the session holds the grant")
    };
    assert_eq!(done.request.covered_by, Some(id_of(Capability::Pay)));
    assert_eq!(done.request.also_covered_by, vec![id_of(Capability::Sign)]);
    assert!(done.request.pending_grant.is_none());
    for grant in &grants {
        assert!(
            grant.uses.iter().any(|u| u.request_id == lease.request.id && !u.cancelled),
            "the lease is a use of the {:?} grant: {grant:?}",
            grant.spec.capability
        );
    }
}

/// With `pay` alone, a lease waits for a person holding both categories.
#[tokio::test]
async fn a_lease_with_only_pay_waits_for_a_person() {
    let mut log = FailureLog::new("compute-orders", "lease-only-pay");
    let (harness, session) = lease_harness(&[(Capability::Pay, 0, LEASE_CAP)]).await;

    let lease = harness
        .raise(recommendation(AcquisitionKind::Lease, 2), Some(&session))
        .await
        .expect("raise the lease");
    log.record(format_args!("raised={lease:?}"));
    assert_lease_waits(&harness, &session, &lease).await;
}

/// With `sign` alone, a lease waits for a person: nothing is paid without the
/// payment capability.
#[tokio::test]
async fn a_lease_with_only_sign_waits_for_a_person() {
    let mut log = FailureLog::new("compute-orders", "lease-only-sign");
    let (harness, session) = lease_harness(&[(Capability::Sign, 0, LEASE_CAP)]).await;

    let lease = harness
        .raise(recommendation(AcquisitionKind::Lease, 2), Some(&session))
        .await
        .expect("raise the lease");
    log.record(format_args!("raised={lease:?}"));
    assert_lease_waits(&harness, &session, &lease).await;
}

/// Over the payment grant's cap, a lease waits for a person even with both
/// capabilities, and even though the signing grant's own cap covers it.
#[tokio::test]
async fn a_lease_over_the_pay_cap_waits_for_a_person() {
    let mut log = FailureLog::new("compute-orders", "lease-over-cap");
    let (harness, session) = lease_harness(&[
        (Capability::Pay, 0, LEASE_CAP),
        (Capability::Sign, 0, 10 * LEASE_CAP),
    ])
    .await;

    let lease = harness
        .raise(recommendation(AcquisitionKind::Lease, 3), Some(&session))
        .await
        .expect("raise the lease");
    log.record(format_args!("raised={lease:?}"));
    assert!(lease.order.total_minor > LEASE_CAP);
    assert_lease_waits(&harness, &session, &lease).await;
}

/// `lease` is pending for a person, no grant covers it, and no use of any of
/// `session`'s grants counts against it.
async fn assert_lease_waits(harness: &Harness, session: &str, lease: &ComputeOrder) {
    assert_eq!(lease.order.requires, vec!["spend.approve", "legal.approve"]);
    assert_eq!(
        lease.request.status,
        LoginStatus::Pending,
        "a person decides"
    );
    assert!(lease.request.covered_by.is_none() && lease.request.pending_grant.is_none());
    assert!(lease.request.also_covered_by.is_empty());
    assert!(
        run_granted_step_sweep_at(&harness.state, in_minutes(30)).await.is_empty(),
        "no granted step is due"
    );
    for grant in harness.grants_of(session).await {
        assert!(
            grant.uses.iter().all(|u| u.request_id != lease.request.id || u.cancelled),
            "a use reserved for a lease no grant set covers is given back: {grant:?}"
        );
    }
    assert_eq!(harness.status_of(session).await, SessionStatus::Paused);
}

fn in_minutes(minutes: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::minutes(minutes))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
