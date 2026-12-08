// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An agent starts a thread with a new address (milestone AQ3 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`;
//! `specs/Communication-Channels.md` EML-AREQ2).
//!
//! Verification entries:
//!
//! 1. `email_first_message_to_new_address_waits_for_approval` — nothing reaches
//!    the outbox until the request is approved; then exactly the approved
//!    (edited) text arrives, from the install's address, once, recorded with
//!    its Message-ID, thread and owner.
//! 2. `email_first_message_rejected_sends_nothing` — a rejected request leaves
//!    the outbox empty and the agent reads the reason, from the message status
//!    and from the resumed session.
//! 3. `email_new_address_hard_bounce_suppresses_resend` — after a delivery
//!    status notification (RFC 3464, a real `multipart/report`) for the new
//!    address, a further send is refused without SMTP traffic, also one that
//!    was approved before the bounce; a soft bounce and a report naming an
//!    address the organization never wrote to suppress nothing.
//!
//! Beyond the entries: a capability grant that covers the message needs no
//! person (and one limited to templates never covers text the agent wrote),
//! an invalid recipient or subject is refused before anything is raised, and
//! one organization's messages and suppressions are invisible to another's.
//!
//! Everything runs against a real Mailpit subprocess (SMTP + HTTP API); no
//! mail leaves the machine. Fixtures are synthetic (`example.test`). Every
//! test writes its full trace to a log file of its own and prints its path
//! only when it fails.

mod email_fixtures;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/person_presence.rs"]
mod person_presence;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstall, CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE,
    EmailApiClient, MailpitHttpEmailApiClient, OutboundEmail, StaticDkimResolver,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    DEFAULT_TENANT_ID, EmailSuppressions, EmailThreadOwner, EmailThreadOwnerKind, TenantContext,
    TenantId,
};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalVerdict, Capability, CapabilityPolicyBody, CeilingEntry,
    CreateCapabilityGrants, CreateTaskRequest, FirstEmailState, FirstEmailStatus, GrantSpec,
    MessageTemplate, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SendFirstEmailRequest, WithdrawApprovalRequest,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::email_agent_threads::{AgentSendError, AgentThreads, BounceOutcome};
use ah_rest_server::email_inbound::{
    EmailInboundDispatcher, ProductionEmailDispatcher, ScriptedEmailDispatcher,
    SingleEmailClientResolver, spawn_mailbox_poll_loop,
};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approvals::{decide_approval_request, withdraw_approval_request};
use ah_rest_server::handlers::capability_policy::put_capability_policy;
use ah_rest_server::handlers::email_outbound::{
    deliver_first_email, get_first_email, lift_email_suppression, list_email_suppressions,
    send_first_email,
};
use ah_rest_server::handlers::session_capabilities::create_capability_grants;
use ah_rest_server::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use ah_rest_server::sdk_auth::SdkAuthContext;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use email_fixtures::{MailpitFixture, MailpitMessageSummary};
use failure_log::FailureLog;

const BOT_EMAIL: &str = "procurement@acme.test";
const DEALER: &str = "sales@dealer.example.test";
const DEALER_TWO: &str = "orders@dealer2.example.test";
/// Another organization (tenant ids are UUIDs).
const OTHER_ORG: &str = "6f1d3a52-8c1e-4b7a-9d44-0e2b7c5a1f90";
const STRANGER: &str = "never-written-to@elsewhere.example.test";
const ORIGINAL_TEXT: &str = "Dear dealer, could you quote ten servers, delivered?";
const SUBJECT: &str = "Quote request for ten servers";

// ---------------------------------------------------------------------------
// Harness

/// Records what a resumed session is handed.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }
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

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "acquire servers".into(),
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

fn claims(sub: &str) -> ah_rest_server::auth::Claims {
    ah_rest_server::auth::Claims {
        sub: sub.to_string(),
        exp: usize::MAX,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: Vec::new(),
        active_team_id: None,
    }
}

/// Who calls: a person (a JWT principal) or an agent (an SDK token scoped to
/// its task and session).
#[derive(Clone)]
enum Caller {
    Person,
    Agent {
        task: String,
        session: String,
    },
    /// An agent's JWT (role `agent`) that is not scoped to a task.
    JwtAgent,
}

impl Caller {
    fn principal(&self) -> RequestPrincipal {
        match self {
            Caller::Person => RequestPrincipal(Some(claims("operator"))),
            Caller::Agent { .. } => RequestPrincipal::default(),
            Caller::JwtAgent => {
                let mut agent = claims("jwt-agent");
                agent.roles = vec!["agent".to_string()];
                RequestPrincipal(Some(agent))
            }
        }
    }

    fn sdk(&self) -> Option<Extension<SdkAuthContext>> {
        match self {
            Caller::Person | Caller::JwtAgent => None,
            Caller::Agent { task, session } => Some(Extension(SdkAuthContext {
                task_id: task.clone(),
                org_id: None,
                active_team_id: None,
                subject: "acq-agent".to_string(),
                role: "worker".to_string(),
                origin: None,
                session_id: Some(session.clone()),
            })),
        }
    }
}

/// A session that belongs to a task of its own, as a running agent's does: the
/// agent's SDK token is scoped to the task, and a session of another task is
/// not the agent's. Returns the task and session ids.
async fn task_bound_session(state: &AppState, tenant: &TenantContext) -> (String, String) {
    let task = format!("task-{}", uuid::Uuid::new_v4());
    ah_local_db::TaskStore::new(state.db.pool(), tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(task.clone())),
            prompt: "acquire servers".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task row");
    let seed = state
        .session_store
        .create_session(&task_request())
        .await
        .expect("session")
        .remove(0);
    let mut internal = state.session_store.get_session(&seed).await.unwrap().expect("session");
    // A session of its own id, persisted under the task.
    let session = format!("ses-{}", uuid::Uuid::new_v4().simple());
    internal.session.id = session.clone();
    state
        .session_store
        .insert_session(internal, Some(task.clone()), None)
        .await
        .expect("insert the task's session");
    (task, session)
}

/// A booted state with one agent mailbox over a real Mailpit.
struct Harness {
    mailpit: MailpitFixture,
    state: AppState,
    install: ChatOrgInstall,
    client: Arc<dyn EmailApiClient>,
    controller: Arc<RecordingController>,
    resolver: Arc<StubGranteeResolver>,
    threads: AgentThreads,
    tenant: TenantContext,
    agent: Caller,
    session: String,
    poll: Option<tokio::task::JoinHandle<()>>,
}

async fn seed_install(
    channel_store: &dyn ChannelStore,
    install_store: &ah_bot_manager::ChatOrgInstallStore,
    mailpit: &MailpitFixture,
    org_id: &str,
    bot_email: &str,
) -> ChatOrgInstall {
    let channel = channel_store
        .create(
            &TenantContext::new(TenantId::new(org_id).expect("org id")),
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");
    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: bot_email.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: org_id.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": bot_email,
                "imap_host": "127.0.0.1",
                "imap_port": 1143,
                "imap_username": "ah-test",
                "imap_password": "ah-test",
                "smtp_host": mailpit.smtp_host,
                "smtp_port": mailpit.smtp_port,
                "smtp_plaintext": true,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row")
}

impl Harness {
    /// Boot the state; `polling` also starts the production email dispatcher
    /// over the mailbox, which is what learns of bounces.
    async fn start(polling: bool) -> Self {
        let mailpit = MailpitFixture::start().await;
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: ":memory:".to_string(),
            ..ServerConfig::default()
        };
        let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();
        let controller = Arc::new(RecordingController::default());
        state.task_controller = Some(controller.clone());
        let resolver = Arc::new(StubGranteeResolver::with(
            WorkspaceRole::Operator,
            person_authority(&[RequestCategory::PublicationApprove]),
        ));
        state.grantee_resolver = resolver.clone();
        // The person confirms every prompt of the operating system (APR-AREQ6).
        state.person_credentials = person_presence::ScriptedPresence::confirming().credentials();
        let dkim = Arc::new(StaticDkimResolver::new());
        let client: Arc<dyn EmailApiClient> = Arc::new(MailpitHttpEmailApiClient::new(
            mailpit.http_api.clone(),
            dkim,
        ));
        state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
            client: client.clone(),
        }));
        let install = seed_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &mailpit,
            DEFAULT_TENANT_ID,
            BOT_EMAIL,
        )
        .await;
        let threads = AgentThreads::new(state.db.clone());
        let poll = polling.then(|| {
            let production = ProductionEmailDispatcher::new(
                ScriptedEmailDispatcher::new("scripted agent reply")
                    as Arc<dyn EmailInboundDispatcher>,
                state.start_token_signer.clone(),
                state.start_token_seen.clone(),
                state.chat_bindings.clone(),
                state.chat_project_bindings.clone(),
                state.chat_org_installs.clone(),
            );
            assert!(production.attach_agent_threads(threads.clone()));
            spawn_mailbox_poll_loop(
                install.clone(),
                client.clone(),
                production as Arc<dyn EmailInboundDispatcher>,
                state.chat_webhook_deliveries.clone(),
                Duration::from_millis(250),
            )
        });
        let (task, session) = task_bound_session(&state, &TenantContext::default()).await;
        Self {
            mailpit,
            state,
            install,
            client,
            controller,
            resolver,
            threads,
            tenant: TenantContext::default(),
            agent: Caller::Agent {
                task,
                session: session.clone(),
            },
            session,
            poll,
        }
    }

    fn person_holds(&self, grants: &[RequestCategory]) {
        self.resolver.set_authority(person_authority(grants));
    }

    async fn start_message(
        &self,
        caller: &Caller,
        request: SendFirstEmailRequest,
    ) -> Result<FirstEmailStatus, ServerError> {
        send_first_email(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Json(request),
        )
        .await
        .map(|json| json.0)
    }

    async fn deliver(&self, caller: &Caller, id: &str) -> Result<FirstEmailStatus, ServerError> {
        self.deliver_as(&self.tenant, caller, id).await
    }

    async fn deliver_as(
        &self,
        tenant: &TenantContext,
        caller: &Caller,
        id: &str,
    ) -> Result<FirstEmailStatus, ServerError> {
        deliver_first_email(
            Extension(tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
        )
        .await
        .map(|json| json.0)
    }

    async fn status_as(
        &self,
        tenant: &TenantContext,
        caller: &Caller,
        id: &str,
    ) -> Result<FirstEmailStatus, ServerError> {
        get_first_email(
            Extension(tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
        )
        .await
        .map(|json| json.0)
    }

    async fn decide(&self, id: &str, body: ApprovalDecisionRequest) -> Result<(), ServerError> {
        decide_approval_request(
            Extension(self.tenant.clone()),
            Extension(Caller::Person.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Path(id.to_string()),
            person_presence::person_headers(&self.state),
            Json(body),
        )
        .await
        .map(|_| ())
    }

    async fn approve(&self, id: &str, edited_text: Option<&str>) {
        self.decide(
            id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Approve,
                edited_text: edited_text.map(str::to_string),
                reason: None,
            },
        )
        .await
        .expect("a person holding publication.approve approves");
    }

    /// A free-text first message to `to`, as the agent.
    async fn agent_writes(&self, to: &str) -> FirstEmailStatus {
        self.start_message(&self.agent, free_text(to))
            .await
            .expect("the agent starts a first message")
    }

    /// The Mailpit messages that came from the mailbox (sent by the server),
    /// not the ones the test injected.
    async fn outbox(&self) -> Vec<MailpitMessageSummary> {
        self.mailpit
            .list_messages()
            .await
            .expect("list Mailpit")
            .into_iter()
            .filter(|message| message.from.address == BOT_EMAIL)
            .collect()
    }

    async fn all_messages(&self) -> usize {
        self.mailpit.list_messages().await.expect("list Mailpit").len()
    }

    /// Wait until `condition` holds (polling), or fail.
    async fn wait_for<F, Fut>(&self, what: &str, mut condition: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if condition().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for {what}");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(poll) = self.poll.take() {
            poll.abort();
        }
    }
}

fn free_text(to: &str) -> SendFirstEmailRequest {
    SendFirstEmailRequest {
        to: to.to_string(),
        subject: Some(SUBJECT.to_string()),
        text: Some(ORIGINAL_TEXT.to_string()),
        ..SendFirstEmailRequest::default()
    }
}

/// A quiet period: "nothing arrives" needs the absence of a late send.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

// ---------------------------------------------------------------------------
// 1. email_first_message_to_new_address_waits_for_approval

#[tokio::test(flavor = "multi_thread")]
async fn email_first_message_to_new_address_waits_for_approval() {
    let mut log = FailureLog::new("email-first-message", "waits-for-approval");
    let h = Harness::start(false).await;

    // The agent starts a thread with an address it has no binding or thread
    // with. The message waits on an approval request.
    let started = h.agent_writes(DEALER).await;
    log.record(format_args!("started: {started:?}"));
    assert_eq!(started.state, FirstEmailState::AwaitingApproval);
    assert_eq!(started.to, DEALER);
    assert_eq!(started.from, BOT_EMAIL);
    assert_eq!(started.approval.category, "publication.approve");
    assert_eq!(started.approval.step.text.as_deref(), Some(ORIGINAL_TEXT));
    assert!(started.sent.is_none());

    // Nothing reaches the outbox while it waits, however often the agent asks.
    settle().await;
    assert!(
        h.outbox().await.is_empty(),
        "nothing is sent before the approval"
    );
    let asked = h.deliver(&h.agent, &started.request_id).await.expect("deliver while pending");
    assert_eq!(asked.state, FirstEmailState::AwaitingApproval);
    settle().await;
    assert!(
        h.outbox().await.is_empty(),
        "asking to deliver an undecided message sends nothing"
    );

    // An agent cannot approve its own message (APR-AREQ2); the message stays
    // unsent.
    let by_agent = h.decide_as(&h.agent, &started.request_id).await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );
    assert!(h.outbox().await.is_empty());

    // The person edits the text and approves. Only now can it go, and what goes
    // is the approved text, not the agent's.
    let edited = "Dear dealer, please quote ten servers, delivered to Rotterdam.";
    h.approve(&started.request_id, Some(edited)).await;
    let approved = h.status_as(&h.tenant, &h.agent, &started.request_id).await.expect("status");
    assert_eq!(approved.state, FirstEmailState::Approved);
    assert!(
        h.outbox().await.is_empty(),
        "approving alone sends nothing: the agent delivers"
    );

    let sent = h.deliver(&h.agent, &started.request_id).await.expect("deliver after approval");
    log.record(format_args!("delivered: {sent:?}"));
    assert_eq!(sent.state, FirstEmailState::Sent);
    let ids = sent.sent.clone().expect("a sent message has its ids");

    h.wait_for("the message in Mailpit", || async {
        h.outbox().await.len() == 1
    })
    .await;
    let outbox = h.outbox().await;
    assert_eq!(outbox.len(), 1, "exactly one message");
    let message = &outbox[0];
    assert_eq!(
        message.from.address, BOT_EMAIL,
        "from the install's address"
    );
    assert_eq!(message.to.len(), 1);
    assert_eq!(message.to[0].address, DEALER);
    assert_eq!(message.subject, SUBJECT);
    let raw = String::from_utf8(h.mailpit.get_raw(&message.id).await.expect("raw")).unwrap();
    assert!(raw.contains(edited), "the approved text arrives: {raw}");
    assert!(
        !raw.contains(ORIGINAL_TEXT),
        "the agent's original text does not: {raw}"
    );
    assert_eq!(
        message.message_id, ids.message_id,
        "the Message-ID the API reports is the one the mail left with"
    );

    // Recorded as in AQ1: Message-ID, thread and owner, so a reply is matched.
    assert_eq!(
        ids.thread_id, ids.message_id,
        "a first message roots its own thread"
    );
    let thread = h
        .threads
        .thread(&h.install, &ids.thread_id)
        .await
        .expect("read the thread")
        .expect("the thread is recorded");
    assert_eq!(thread.subject, SUBJECT);
    assert_eq!(
        thread.owner,
        EmailThreadOwner {
            kind: EmailThreadOwnerKind::Session,
            id: h.session.clone()
        },
        "the session that wrote it owns the thread"
    );
    let transcript = h.threads.transcript(&h.install, &ids.thread_id).await.expect("transcript");
    assert_eq!(transcript.len(), 1);
    assert_eq!(transcript[0].content, edited);

    // Delivering again returns the same message and sends nothing more.
    let again = h.deliver(&h.agent, &started.request_id).await.expect("deliver again");
    assert_eq!(again.state, FirstEmailState::Sent);
    assert_eq!(again.sent, sent.sent);
    settle().await;
    assert_eq!(h.outbox().await.len(), 1, "a second delivery sends nothing");
}

impl Harness {
    /// An approval attempt by `caller` (an agent's is refused).
    async fn decide_as(&self, caller: &Caller, id: &str) -> Result<(), ServerError> {
        decide_approval_request(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            match caller {
                Caller::Person => person_presence::person_headers(&self.state),
                _ => axum::http::HeaderMap::new(),
            },
            Json(ApprovalDecisionRequest {
                decision: ApprovalVerdict::Approve,
                edited_text: None,
                reason: None,
            }),
        )
        .await
        .map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// 2. email_first_message_rejected_sends_nothing

#[tokio::test(flavor = "multi_thread")]
async fn email_first_message_rejected_sends_nothing() {
    let mut log = FailureLog::new("email-first-message", "rejected-sends-nothing");
    let h = Harness::start(false).await;

    let started = h.agent_writes(DEALER).await;
    assert_eq!(started.state, FirstEmailState::AwaitingApproval);

    let reason = "this dealer is not on the approved vendor list";
    h.decide(
        &started.request_id,
        ApprovalDecisionRequest {
            decision: ApprovalVerdict::Reject,
            edited_text: None,
            reason: Some(reason.to_string()),
        },
    )
    .await
    .expect("a person rejects");

    // The agent sees the reason when it asks, and as the message the resumed
    // session is handed.
    let asked = h.deliver(&h.agent, &started.request_id).await.expect("deliver after rejection");
    log.record(format_args!("after rejection: {asked:?}"));
    assert_eq!(asked.state, FirstEmailState::Rejected);
    assert_eq!(asked.reason.as_deref(), Some(reason));
    assert!(asked.sent.is_none());
    let told = h.controller.injected_for(&h.session);
    assert!(
        told.iter()
            .any(|message| message.contains(reason) && message.contains("rejected")),
        "the parked session is told why: {told:?}"
    );

    // Asking again, or asking for its status, still sends nothing.
    let again = h.deliver(&h.agent, &started.request_id).await.expect("deliver again");
    assert_eq!(again.state, FirstEmailState::Rejected);
    let read = h.status_as(&h.tenant, &h.agent, &started.request_id).await.expect("status");
    assert_eq!(read.state, FirstEmailState::Rejected);
    settle().await;
    assert!(
        h.outbox().await.is_empty(),
        "a rejected message sends nothing"
    );
    assert_eq!(h.all_messages().await, 0, "the Mailpit outbox is empty");

    // A rejected request cannot be approved afterwards.
    let late = h.decide_as_person_approve(&started.request_id).await;
    assert!(late.is_err(), "a decided request is not decided again");
    let still = h.deliver(&h.agent, &started.request_id).await.expect("deliver");
    assert_eq!(still.state, FirstEmailState::Rejected);
    settle().await;
    assert_eq!(h.all_messages().await, 0);

    // A withdrawn request sends nothing either, and says so.
    let second = h.agent_writes(DEALER_TWO).await;
    let _withdrawn = withdraw_approval_request(
        Extension(h.tenant.clone()),
        Extension(h.agent.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        h.agent.sdk(),
        State(h.state.clone()),
        Path(second.request_id.clone()),
        Some(Json(WithdrawApprovalRequest {
            reason: Some("no longer needed".into()),
        })),
    )
    .await
    .expect("the agent withdraws its own request");
    let withdrawn = h.deliver(&h.agent, &second.request_id).await.expect("deliver");
    assert_eq!(withdrawn.state, FirstEmailState::Withdrawn);
    settle().await;
    assert_eq!(
        h.all_messages().await,
        0,
        "a withdrawn message sends nothing"
    );
}

impl Harness {
    async fn decide_as_person_approve(&self, id: &str) -> Result<(), ServerError> {
        self.decide(
            id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Approve,
                edited_text: None,
                reason: None,
            },
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// 3. email_new_address_hard_bounce_suppresses_resend

/// A delivery status notification as an MTA sends it: a `multipart/report`
/// (RFC 6522) of a human-readable part, a `message/delivery-status` part
/// (RFC 3464) and the returned original's headers.
/// <https://www.rfc-editor.org/rfc/rfc3464#section-2>
fn dsn(recipient: &str, status: &str, original_message_id: &str) -> Vec<u8> {
    // Each report is a message of its own (the inbound path drops a Message-ID
    // it has already seen).
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // An MTA that gives up reports `failed`; the status class says whether the
    // failure is permanent (5) or a persistent transient one (4).
    let action = "failed";
    format!(
        "From: Mail Delivery System <MAILER-DAEMON@mta.example.test>\r\n\
         To: {BOT_EMAIL}\r\n\
         Subject: Undelivered Mail Returned to Sender\r\n\
         Message-ID: <dsn-{serial}-{status}-{recipient}@mta.example.test>\r\n\
         Date: Fri, 13 Nov 2026 10:00:00 +0000\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/report; report-type=delivery-status; boundary=\"dsn-boundary\"\r\n\
         \r\n\
         --dsn-boundary\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         This is the mail system at host mta.example.test.\r\n\
         I'm sorry to have to inform you that your message could not be delivered.\r\n\
         \r\n\
         --dsn-boundary\r\n\
         Content-Type: message/delivery-status\r\n\
         \r\n\
         Reporting-MTA: dns; mta.example.test\r\n\
         \r\n\
         Final-Recipient: rfc822; {recipient}\r\n\
         Action: {action}\r\n\
         Status: {status}\r\n\
         Diagnostic-Code: smtp; 550 {status} Mailbox unavailable\r\n\
         \r\n\
         --dsn-boundary\r\n\
         Content-Type: text/rfc822-headers\r\n\
         \r\n\
         From: {BOT_EMAIL}\r\n\
         To: {recipient}\r\n\
         Subject: {SUBJECT}\r\n\
         Message-ID: <{original_message_id}>\r\n\
         \r\n\
         --dsn-boundary--\r\n"
    )
    .into_bytes()
}

#[tokio::test(flavor = "multi_thread")]
async fn email_new_address_hard_bounce_suppresses_resend() {
    let mut log = FailureLog::new("email-first-message", "hard-bounce-suppresses");
    let h = Harness::start(true).await;
    h.person_holds(&[RequestCategory::PublicationApprove]);

    // The agent writes to a new address; the mail goes out once approved.
    let first = h.agent_writes(DEALER).await;
    h.approve(&first.request_id, None).await;
    let sent = h.deliver(&h.agent, &first.request_id).await.expect("deliver");
    assert_eq!(sent.state, FirstEmailState::Sent);
    let first_id = sent.sent.clone().expect("ids").message_id;

    // A second message to the same address is already waiting for its
    // approval when the bounce arrives.
    let queued = h.agent_writes(DEALER).await;
    assert_eq!(queued.state, FirstEmailState::AwaitingApproval);
    // And one to another address, which will only soft-bounce.
    let second_dealer = h.agent_writes(DEALER_TWO).await;
    h.approve(&second_dealer.request_id, None).await;
    let second_sent = h.deliver(&h.agent, &second_dealer.request_id).await.expect("deliver");
    let second_id = second_sent.sent.clone().expect("ids").message_id;
    h.wait_for("both first messages in Mailpit", || async {
        h.outbox().await.len() == 2
    })
    .await;

    // A report naming an address the organization never wrote to proves
    // nothing about its mail and suppresses nothing.
    h.mailpit
        .inject_raw(
            "MAILER-DAEMON@mta.example.test",
            BOT_EMAIL,
            &dsn(STRANGER, "5.1.1", "forged@acme.test"),
        )
        .await
        .expect("inject a DSN for a stranger");
    // A soft bounce (RFC 3463 class 4, a persistent transient failure) is not a
    // reason to stop writing.
    h.mailpit
        .inject_raw(
            "MAILER-DAEMON@mta.example.test",
            BOT_EMAIL,
            &dsn(DEALER_TWO, "4.2.2", &second_id),
        )
        .await
        .expect("inject a soft DSN");
    // The hard bounce: the address does not exist (RFC 3463 5.1.1).
    h.mailpit
        .inject_raw(
            "MAILER-DAEMON@mta.example.test",
            BOT_EMAIL,
            &dsn(DEALER, "5.1.1", &first_id),
        )
        .await
        .expect("inject a hard DSN");

    h.wait_for("the hard bounce to suppress the address", || async {
        h.threads.suppression(&h.install, DEALER).await.expect("read").is_some()
    })
    .await;
    // The two DSNs injected before it were consumed in order.
    let suppression = h.threads.suppression(&h.install, DEALER).await.unwrap().expect("suppressed");
    log.record(format_args!("suppression: {suppression:?}"));
    assert_eq!(suppression.code, "5.1.1");
    assert_eq!(suppression.reason.as_str(), "hard_bounce");
    assert_eq!(suppression.channel_id, h.install.channel_id);
    assert!(
        h.threads.suppression(&h.install, STRANGER).await.unwrap().is_none(),
        "a report for an address nobody wrote to suppresses nothing"
    );
    assert!(
        h.threads.suppression(&h.install, DEALER_TWO).await.unwrap().is_none(),
        "a soft bounce suppresses nothing"
    );

    // Everything the mailbox will have sent is in Mailpit now. From here on,
    // the message count must not move: no send reaches SMTP.
    let before = h.all_messages().await;

    // A new message to the suppressed address is refused outright, and no
    // approval request is raised for it.
    let refused = h.start_message(&h.agent, free_text(DEALER)).await;
    assert!(
        matches!(&refused, Err(ServerError::Conflict(why)) if why.contains("suppressed")),
        "{refused:?}"
    );

    // The message approved after the bounce is refused too, at the send.
    h.approve(&queued.request_id, None).await;
    let late = h.deliver(&h.agent, &queued.request_id).await.expect("deliver the queued one");
    log.record(format_args!("queued after the bounce: {late:?}"));
    assert_eq!(late.state, FirstEmailState::Refused);
    assert!(
        late.reason.as_deref().is_some_and(|why| why.contains("suppressed")),
        "the agent reads why: {late:?}"
    );
    assert!(late.sent.is_none());

    // The one recorded send path refuses it as well, whoever calls it.
    let direct = h
        .threads
        .send(
            &h.install,
            &h.client,
            &EmailThreadOwner {
                kind: EmailThreadOwnerKind::Agent,
                id: "agent-x".to_string(),
            },
            OutboundEmail {
                from: BOT_EMAIL.to_string(),
                to: vec![DEALER.to_string()],
                cc: Vec::new(),
                subject: "Another attempt".to_string(),
                text_body: "Sorry to ask again.".to_string(),
                html_body: None,
                in_reply_to: None,
                references: Vec::new(),
            },
        )
        .await
        .expect_err("a send to a suppressed address is refused");
    assert!(
        matches!(
            direct.downcast_ref::<AgentSendError>(),
            Some(AgentSendError::Suppressed {
                reason: "hard_bounce",
                ..
            })
        ),
        "{direct:?}"
    );

    settle().await;
    assert_eq!(
        h.all_messages().await,
        before,
        "no SMTP traffic after the bounce"
    );

    // The address that only soft-bounced can still be written to.
    let still_open = h.agent_writes(DEALER_TWO).await;
    assert_eq!(still_open.state, FirstEmailState::AwaitingApproval);

    // Suppression is the organization's: another organization's mailbox is
    // not affected, and the person can lift the one that is.
    let other_org = TenantContext::new(TenantId::new(OTHER_ORG).expect("org id"));
    let mut tx = h.state.db.begin_tenant_tx(OTHER_ORG).await.unwrap();
    assert!(
        EmailSuppressions::find(tx.as_mut(), OTHER_ORG, DEALER).await.unwrap().is_none(),
        "another organization has no suppression for the address"
    );
    tx.commit().await.unwrap();
    let foreign = h.status_as(&other_org, &Caller::Person, &first.request_id).await;
    assert!(
        matches!(foreign, Err(ServerError::NotFound(_))),
        "{foreign:?}"
    );

    let listed = list_email_suppressions(
        Extension(h.tenant.clone()),
        Extension(Caller::Person.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(h.state.clone()),
    )
    .await
    .expect("a person lists suppressions")
    .0;
    assert_eq!(listed.total, 1);
    assert_eq!(listed.items[0].address, DEALER);
    let by_agent = lift_email_suppression(
        Extension(h.tenant.clone()),
        Extension(h.agent.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        h.agent.sdk(),
        State(h.state.clone()),
        Path(DEALER.to_string()),
    )
    .await;
    assert!(
        matches!(by_agent, Err(ServerError::Forbidden(_))),
        "{by_agent:?}"
    );
    lift_email_suppression(
        Extension(h.tenant.clone()),
        Extension(Caller::Person.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(h.state.clone()),
        Path(DEALER.to_string()),
    )
    .await
    .expect("a person lifts the suppression");
    assert!(h.threads.suppression(&h.install, DEALER).await.unwrap().is_none());
}

/// A report suppresses an address only when it proves it is about a message
/// this mailbox sent to that address: a forged report that names an address the
/// organization wrote to, but not the (unguessable, recorded) `Message-ID` of a
/// message sent to it, suppresses nothing. The genuine report that follows does.
#[tokio::test(flavor = "multi_thread")]
async fn email_forged_bounce_report_does_not_suppress() {
    let mut log = FailureLog::new("email-first-message", "forged-bounce");
    let h = Harness::start(true).await;
    h.person_holds(&[RequestCategory::PublicationApprove]);

    // The organization wrote to the dealer, and to a second one.
    let first = h.agent_writes(DEALER).await;
    h.approve(&first.request_id, None).await;
    let sent = h.deliver(&h.agent, &first.request_id).await.expect("deliver");
    let first_id = sent.sent.clone().expect("ids").message_id;
    let second = h.agent_writes(DEALER_TWO).await;
    h.approve(&second.request_id, None).await;
    let second_sent = h.deliver(&h.agent, &second.request_id).await.expect("deliver");
    let second_id = second_sent.sent.clone().expect("ids").message_id;

    // Forged reports for the dealer, from a stranger who knows only the address
    // (it is in every header the dealer's counterparties see): the report
    // carries no original Message-ID, a made-up one, or one of a message sent
    // to somebody else.
    for original in ["", "guessed-by-the-forger@acme.test", second_id.as_str()] {
        h.mailpit
            .inject_raw(
                "MAILER-DAEMON@mta.example.test",
                BOT_EMAIL,
                &dsn(DEALER, "5.1.1", original),
            )
            .await
            .expect("inject a forged DSN");
    }
    // A genuine report for the second dealer follows; reports are consumed in
    // order, so once it has taken effect the forged ones have been handled.
    h.mailpit
        .inject_raw(
            "MAILER-DAEMON@mta.example.test",
            BOT_EMAIL,
            &dsn(DEALER_TWO, "5.1.1", &second_id),
        )
        .await
        .expect("inject a genuine DSN");
    h.wait_for("the genuine report to suppress its address", || async {
        h.threads.suppression(&h.install, DEALER_TWO).await.expect("read").is_some()
    })
    .await;
    log.record(format_args!("first message id: {first_id}"));
    assert!(
        h.threads.suppression(&h.install, DEALER).await.unwrap().is_none(),
        "a report that does not name a message sent to the address suppresses nothing"
    );

    // The genuine report for the dealer does.
    h.mailpit
        .inject_raw(
            "MAILER-DAEMON@mta.example.test",
            BOT_EMAIL,
            &dsn(DEALER, "5.1.1", &first_id),
        )
        .await
        .expect("inject the genuine DSN");
    h.wait_for("the genuine report to suppress the dealer", || async {
        h.threads.suppression(&h.install, DEALER).await.expect("read").is_some()
    })
    .await;
}

/// A report whose DKIM signature failed is never trusted, even one that names a
/// recorded message (the inbound path lets a DKIM failure through when the
/// sender's DMARC policy is `none`).
#[tokio::test(flavor = "multi_thread")]
async fn email_bounce_report_failing_dkim_does_not_suppress() {
    let _log = FailureLog::new("email-first-message", "bounce-dkim");
    let h = Harness::start(false).await;
    h.person_holds(&[RequestCategory::PublicationApprove]);
    let first = h.agent_writes(DEALER).await;
    h.approve(&first.request_id, None).await;
    let sent = h.deliver(&h.agent, &first.request_id).await.expect("deliver");
    let first_id = sent.sent.clone().expect("ids").message_id;
    let report = ah_bot_manager::EmailBounceInfo {
        failed_recipient: DEALER.to_string(),
        code: "5.1.1".to_string(),
        kind: ah_bot_manager::EmailBounceKind::Hard,
        original_message_id: first_id,
    };
    let outcome = h
        .threads
        .learn_from_bounce(&h.install, &report, ah_bot_manager::EmailDkimResult::Fail)
        .await
        .expect("learn");
    assert_eq!(outcome, BounceOutcome::Unauthenticated);
    assert!(h.threads.suppression(&h.install, DEALER).await.unwrap().is_none());
    // The same report without a failed signature (an MTA's report is normally
    // unsigned) is trusted for what it proves.
    let outcome = h
        .threads
        .learn_from_bounce(&h.install, &report, ah_bot_manager::EmailDkimResult::None)
        .await
        .expect("learn");
    assert!(
        matches!(outcome, BounceOutcome::Suppressed(_)),
        "{outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Beyond the entries

fn grant(capability: Capability, window: u64, templates: &[&str]) -> GrantSpec {
    GrantSpec {
        capability,
        limits: ah_rest_api_contract::CapabilityLimits {
            templates: templates.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        },
        cancel_window_seconds: Some(window),
        expires_at: None,
        duration_seconds: Some(3600),
        deny: false,
    }
}

impl Harness {
    /// The workspace policy: a ceiling for messaging new counterparties and one
    /// approved email template.
    async fn operator_policy(&self) {
        self.person_holds(&[
            RequestCategory::OrgChange,
            RequestCategory::PublicationApprove,
            RequestCategory::SpendApprove,
        ]);
        let _policy = put_capability_policy(
            Extension(self.tenant.clone()),
            Extension(Caller::Person.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            Path("workspace".to_string()),
            axum::extract::Query(Default::default()),
            person_presence::person_headers(&self.state),
            Json(ah_rest_api_contract::CapabilityPolicyUpdate::from(
                CapabilityPolicyBody {
                    ceiling: vec![CeilingEntry {
                        capability: Capability::MessageNew,
                        limits: Default::default(),
                        min_cancel_window_seconds: None,
                        max_duration_seconds: None,
                    }],
                    templates: [(
                        "intro-quote".to_string(),
                        MessageTemplate {
                            body: "Dear {{seller}}, we would like a quote for {{item}}."
                                .to_string(),
                            subject: Some("Quote request: {{item}}".to_string()),
                        },
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                },
            )),
        )
        .await
        .expect("set the workspace policy");
    }

    async fn grant_to_session(&self, spec: GrantSpec) {
        let _grants = create_capability_grants(
            Extension(self.tenant.clone()),
            Extension(Caller::Person.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            None,
            State(self.state.clone()),
            person_presence::person_headers(&self.state),
            Json(CreateCapabilityGrants {
                session_id: self.session.clone(),
                profile: None,
                grants: vec![spec],
            }),
        )
        .await
        .expect("a person grants the capability");
    }
}

/// A session whose standing grant covers the message needs no person for it;
/// one limited to templates never covers the agent's own words.
#[tokio::test(flavor = "multi_thread")]
async fn email_first_message_covered_by_a_grant_needs_no_person() {
    let mut log = FailureLog::new("email-first-message", "covered-by-grant");
    let h = Harness::start(false).await;
    h.operator_policy().await;

    // Nothing is granted by default.
    let before = h.agent_writes(DEALER).await;
    assert_eq!(before.state, FirstEmailState::AwaitingApproval);

    // A grant limited to templates, with no cancel window: text the agent
    // wrote still waits for a person.
    h.grant_to_session(grant(Capability::MessageNew, 0, &["intro-quote"])).await;
    let free = h.agent_writes(DEALER_TWO).await;
    assert_eq!(
        free.state,
        FirstEmailState::AwaitingApproval,
        "text the agent wrote is not covered by a template grant"
    );
    settle().await;
    assert!(h.outbox().await.is_empty(), "still nothing sent");

    // The same session asking Agent Harbor to render the approved template is
    // covered: sent at once, with the template's own subject and wording, and
    // no person decided it.
    let templated = h
        .start_message(
            &h.agent,
            SendFirstEmailRequest {
                to: "buyer-desk@dealer3.example.test".to_string(),
                template: Some("intro-quote".to_string()),
                template_fields: Some(
                    [("seller", "Dealer Three"), ("item", "ten servers")]
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
                ..SendFirstEmailRequest::default()
            },
        )
        .await
        .expect("a template message");
    log.record(format_args!("templated: {templated:?}"));
    assert_eq!(templated.state, FirstEmailState::Sent);
    assert!(
        templated.approval.covered_by.is_some(),
        "a grant covered it"
    );
    assert_eq!(templated.subject, "Quote request: ten servers");
    h.wait_for("the covered message in Mailpit", || async {
        h.outbox().await.len() == 1
    })
    .await;
    let message = h.outbox().await.remove(0);
    assert_eq!(message.subject, "Quote request: ten servers");
    let raw = String::from_utf8(h.mailpit.get_raw(&message.id).await.unwrap()).unwrap();
    assert!(
        raw.contains("Dear Dealer Three, we would like a quote for ten servers."),
        "{raw}"
    );

    // An agent cannot supply its own subject or text next to a template, or
    // name a template the policy does not hold.
    for bad in [
        SendFirstEmailRequest {
            subject: Some("Injected".into()),
            template: Some("intro-quote".into()),
            template_fields: Some(Default::default()),
            to: DEALER.into(),
            ..Default::default()
        },
        SendFirstEmailRequest {
            template: Some("no-such-template".into()),
            template_fields: Some(Default::default()),
            to: DEALER.into(),
            ..Default::default()
        },
        SendFirstEmailRequest {
            template: Some("intro-quote".into()),
            template_fields: Some(
                [
                    ("seller", "Dealer"),
                    ("item", "y\r\nBcc: victim@example.test"),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ),
            to: DEALER.into(),
            ..Default::default()
        },
    ] {
        let refused = h.start_message(&h.agent, bad).await;
        assert!(
            matches!(refused, Err(ServerError::BadRequest(_))),
            "{refused:?}"
        );
    }
}

/// An invalid recipient, subject or text is refused before any request is
/// raised and before anything is sent; a request cannot name a session of
/// another task.
#[tokio::test(flavor = "multi_thread")]
async fn email_first_message_refuses_invalid_input_before_raising_anything() {
    let mut log = FailureLog::new("email-first-message", "invalid-input");
    let h = Harness::start(false).await;
    let invalid: Vec<(&str, SendFirstEmailRequest)> = vec![
        (
            "CRLF recipient",
            SendFirstEmailRequest {
                to: format!("{DEALER}\r\nBcc: victim@example.test"),
                ..free_text(DEALER)
            },
        ),
        (
            "address list",
            SendFirstEmailRequest {
                to: format!("{DEALER}, {DEALER_TWO}"),
                ..free_text(DEALER)
            },
        ),
        (
            "display name",
            SendFirstEmailRequest {
                to: format!("Dealer <{DEALER}>"),
                ..free_text(DEALER)
            },
        ),
        (
            "CRLF subject",
            SendFirstEmailRequest {
                subject: Some("Quote\r\nBcc: victim@example.test".into()),
                ..free_text(DEALER)
            },
        ),
        (
            "no text",
            SendFirstEmailRequest {
                text: None,
                ..free_text(DEALER)
            },
        ),
        (
            "empty subject",
            SendFirstEmailRequest {
                subject: Some("  ".into()),
                ..free_text(DEALER)
            },
        ),
        (
            "oversize text",
            SendFirstEmailRequest {
                text: Some("t".repeat(32 * 1024 + 1)),
                ..free_text(DEALER)
            },
        ),
        ("the mailbox itself", free_text(BOT_EMAIL)),
        (
            "too much evidence",
            SendFirstEmailRequest {
                evidence: (0..21)
                    .map(|n| ah_rest_api_contract::ApprovalEvidence {
                        kind: "thread".into(),
                        label: format!("e{n}"),
                        reference: None,
                        excerpt: None,
                    })
                    .collect(),
                ..free_text(DEALER)
            },
        ),
        (
            "unknown mailbox",
            SendFirstEmailRequest {
                channel_id: Some("no-such-channel".into()),
                ..free_text(DEALER)
            },
        ),
    ];
    for (what, request) in invalid {
        let refused = h.start_message(&h.agent, request).await;
        log.record(format_args!("{what}: {refused:?}"));
        assert!(
            matches!(
                refused,
                Err(ServerError::BadRequest(_) | ServerError::NotFound(_))
            ),
            "{what}: {refused:?}"
        );
    }
    let raised = ah_local_db::LoginRequestStore::new(h.state.db.as_ref(), &h.tenant)
        .list(&ah_local_db::LoginRequestFilter {
            kind: Some(ah_local_db::RequestKind::Approval),
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert!(
        raised.is_empty(),
        "an invalid message raises no request: {raised:?}"
    );
    settle().await;
    assert_eq!(h.all_messages().await, 0);

    // An agent cannot ride another session's grants by naming it.
    let (_, other_session) = task_bound_session(&h.state, &h.tenant).await;
    let (task, _) = match &h.agent {
        Caller::Agent { task, session } => (task.clone(), session.clone()),
        Caller::Person | Caller::JwtAgent => unreachable!(),
    };
    let impostor = Caller::Agent {
        task,
        session: other_session,
    };
    let refused = h.start_message(&impostor, free_text(DEALER)).await;
    assert!(
        matches!(refused, Err(ServerError::Forbidden(_))),
        "{refused:?}"
    );
    // Nor by the body, next to a token of its own: the token's session wins,
    // so another task's session is never the one used.
    let (_, third_session) = task_bound_session(&h.state, &h.tenant).await;
    let named = h
        .start_message(
            &h.agent,
            SendFirstEmailRequest {
                session_id: Some(third_session.clone()),
                ..free_text(DEALER)
            },
        )
        .await
        .expect("the agent's own session is used");
    assert_ne!(
        named.approval.session_id.as_deref(),
        Some(third_session.as_str())
    );
    assert_eq!(
        named.approval.session_id.as_deref(),
        Some(h.session.as_str())
    );
    // An agent JWT with no task to check a session against cannot name one.
    let by_jwt = h
        .start_message(
            &Caller::JwtAgent,
            SendFirstEmailRequest {
                session_id: Some(h.session.clone()),
                ..free_text(DEALER)
            },
        )
        .await;
    assert!(
        matches!(by_jwt, Err(ServerError::Forbidden(_))),
        "{by_jwt:?}"
    );
}

/// One organization's first messages are invisible to another's, and a
/// suppression of one is not the other's.
#[tokio::test(flavor = "multi_thread")]
async fn email_first_message_is_scoped_to_its_organization() {
    let _log = FailureLog::new("email-first-message", "org-scope");
    let h = Harness::start(false).await;
    let started = h.agent_writes(DEALER).await;
    let other = TenantContext::new(TenantId::new(OTHER_ORG).expect("org id"));
    for result in [
        h.status_as(&other, &Caller::Person, &started.request_id).await,
        h.deliver_as(&other, &Caller::Person, &started.request_id).await,
    ] {
        assert!(
            matches!(result, Err(ServerError::NotFound(_))),
            "{result:?}"
        );
    }
    // Another organization has no mailbox of its own here, so it cannot send
    // through this one.
    let foreign = send_first_email(
        Extension(other.clone()),
        Extension(Caller::Person.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(h.state.clone()),
        Json(free_text(DEALER)),
    )
    .await;
    assert!(
        matches!(foreign, Err(ServerError::NotFound(_))),
        "{foreign:?}"
    );

    // A hard bounce at this organization's mailbox suppresses for it only.
    let outcome = h
        .threads
        .learn_from_bounce(
            &h.install,
            &ah_bot_manager::EmailBounceInfo {
                failed_recipient: DEALER.to_string(),
                code: "5.1.1".to_string(),
                kind: ah_bot_manager::EmailBounceKind::Hard,
                original_message_id: String::new(),
            },
            ah_bot_manager::EmailDkimResult::None,
        )
        .await
        .expect("learn");
    // Nothing was ever sent to the dealer (the first message still waits), so
    // the report is not about this organization's mail.
    assert_eq!(outcome, BounceOutcome::NotOurs);
}
