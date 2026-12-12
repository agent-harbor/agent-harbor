// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked correspondence and follow-ups (milestone AQ5 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`;
//! `specs/Communication-Channels.md` EML-AREQ3).
//!
//! Verification entries:
//!
//! 1. `correspondence_reply_cancels_follow_up` - a reply on a tracked thread
//!    deletes its pending follow-up task and shows the thread as waiting on us
//!    with one new reply.
//! 2. `correspondence_overdue_follow_up_prepares_reminder` - with no reply by
//!    the follow-up instant (a real Runner fires the one-shot task), a reminder
//!    is prepared and, without the messaging capability, waits on an approval
//!    request; once approved, the server sends it in the thread.
//! 3. `correspondence_reply_new_until_recorded` - the reply stays new across
//!    restarts until a summary is recorded, then is shown with that summary.
//!
//! Beyond the entries: a grant that covers the reminder needs no person, a
//! reply makes a waiting reminder stale, input is validated and bounded, and
//! threads are scoped to their organization and (for an agent) their owner.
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
    EmailApiClient, MailpitHttpEmailApiClient, StaticDkimResolver,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext, TenantId};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalVerdict, Capability, CapabilityPolicyBody, CeilingEntry,
    CreateCapabilityGrants, CreateTaskRequest, FirstEmailState, FirstEmailStatus, GrantSpec,
    MessageTemplate, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SendFirstEmailRequest,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::email_agent_threads::AgentThreads;
use ah_rest_server::email_inbound::{
    EmailInboundDispatcher, ProductionEmailDispatcher, SingleEmailClientResolver,
    spawn_mailbox_poll_loop,
};
use ah_rest_server::error::ServerError;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::approvals::decide_approval_request;
use ah_rest_server::handlers::capability_policy::put_capability_policy;
use ah_rest_server::handlers::email_outbound::{
    deliver_first_email, get_first_email, send_first_email,
};
use ah_rest_server::handlers::session_capabilities::create_capability_grants;
use ah_rest_server::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use ah_rest_server::sdk_auth::SdkAuthContext;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use cfdkim::DkimPrivateKey;
use email_fixtures::{MailpitFixture, MailpitMessageSummary};
use failure_log::FailureLog;
use rsa::pkcs8::DecodePrivateKey;

const BOT_EMAIL: &str = "procurement@acme.test";
const DEALER: &str = "sales@example.test";
const VENDOR_DOMAIN: &str = "example.test";
/// Another organization (tenant ids are UUIDs).
const OTHER_ORG: &str = "6f1d3a52-8c1e-4b7a-9d44-0e2b7c5a1f90";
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

/// The inner dispatcher of the production one: takes every message and does
/// nothing with it, so the mailbox's outbox holds only what the tests send (a
/// scripted reply would be mail from the mailbox too).
struct QuietDispatcher;

#[async_trait]
impl EmailInboundDispatcher for QuietDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ah_bot_manager::adapters::email::events::ParsedEmailEvent,
        client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        let org = ah_rest_server::email_inbound::install_to_org(&install);
        let _ = client.mark_as_seen(&org, event.uid).await;
        Ok(())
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
    controller: Arc<RecordingController>,
    resolver: Arc<StubGranteeResolver>,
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
        Self::start_on(polling, ":memory:").await
    }

    /// [`Self::start`] over the database `database_path` (a file, to restart
    /// over the same records).
    async fn start_on(polling: bool, database_path: &str) -> Self {
        Self::start_over(polling, database_path, true).await
    }

    /// [`Self::start_on`]; `seed` makes the mailbox (a restart over a database
    /// that has it does not).
    async fn start_over(polling: bool, database_path: &str, seed: bool) -> Self {
        let mailpit = MailpitFixture::start().await;
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: database_path.to_string(),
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
        let dkim = Arc::new(StaticDkimResolver::new().with_record(
            format!("{TEST_SELECTOR}._domainkey.{VENDOR_DOMAIN}"),
            vec![TEST_DKIM_PUBLIC_TXT_RECORD.to_string()],
        ));
        let client: Arc<dyn EmailApiClient> = Arc::new(MailpitHttpEmailApiClient::new(
            mailpit.http_api.clone(),
            dkim,
        ));
        state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
            client: client.clone(),
        }));
        let install = if seed {
            seed_install(
                state.channel_store.as_ref(),
                state.chat_org_installs.as_ref(),
                &mailpit,
                DEFAULT_TENANT_ID,
                BOT_EMAIL,
            )
            .await
        } else {
            state
                .chat_org_installs
                .list_active_for_tenant(EMAIL_CHANNEL_TYPE, DEFAULT_TENANT_ID)
                .await
                .expect("list the mailboxes")
                .remove(0)
        };
        let threads = AgentThreads::for_state(&state);
        let poll = polling.then(|| {
            let production = ProductionEmailDispatcher::new(
                Arc::new(QuietDispatcher) as Arc<dyn EmailInboundDispatcher>,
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
            controller,
            resolver,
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

// A synthetic RSA key pair generated for tests only; the public half is
// published in the static DNS fixture below.
const TEST_DKIM_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIICdgIBADANBgkqhkiG9w0BAQEFAASCAmAwggJcAgEAAoGBAL/VOnQQ25cUJVpM\n\
z6xjPNLfzbD+ZbuWBc7gyDARMooqVa9kOLidrq5lxkt7K4Nb8CcE9+OxpZBQ42Rk\n\
LvMGHAa+1rgoYysTDROJotzOHhGK2EpvNonJ4wQYY8kqvNritZR+dch+1otOBbCn\n\
4t/6ghsHQISetDDPZpZr4G0XOtHVAgMBAAECgYEAjkw3bf1LRohVJOSxcCi055/I\n\
TrCG+l1QtaMcHDvFh6Pbp5zqTlf5SbiJHViicHB0dh1DXI1cSO8XnlKKWQ+BHVy1\n\
SYQWhis5L8H7+UfaqOJCn0nOht27loyd2rcsB32Y5THvmDsa6/WF5+RYlUs3ZTN5\n\
nJA+nBXZKoq6/vdFPgECQQD5y1riMViaBr38ICLg0Nyorp8QB/QlRAHh2seA6ZDr\n\
vZm8x2vRm3KSSk0pPeLEWPwW0EaLFy3eRdm+upxoLuyVAkEAxJk/4gEGu8z42CxL\n\
YnLgHhTka8za5laMILX7PngkWLliTWIZbTDHvYXryYuRH44xmOSD1JgyWAIDZh9p\n\
0R3AQQJAAKXgZHnQSwX9dCv5KzAfgmiBjR8YKQiWIKnanqD8eUASqAS0aOTIVUzQ\n\
Cm1Yqz232a9Mn4u92LfBqtb9FOAaSQJAXfjavk67Rz1cnQffKLm8QuS9ooGTCJLJ\n\
/EDATUXkKbzDLjX77WNptj+zSu05exnevzRLh20Qc1zS/xd43woXgQJAE9u7Fhh2\n\
6LDam7nLXYjgqAQ5oxn81MYUaKJdLdNDE3h3AYkWWHtHOQloGuzGaVYBdavYTkhM\n\
rmhhERw+M4M/uA==\n\
-----END PRIVATE KEY-----\n";

const TEST_DKIM_PUBLIC_TXT_RECORD: &str = "v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC/1Tp0ENuXFCVaTM+sYzzS382w/mW7lgXO4MgwETKKKlWvZDi4na6uZcZLeyuDW/AnBPfjsaWQUONkZC7zBhwGvta4KGMrEw0TiaLczh4RithKbzaJyeMEGGPJKrza4rWUfnXIftaLTgWwp+Lf+oIbB0CEnrQwz2aWa+BtFzrR1QIDAQAB";

const TEST_SELECTOR: &str = "ahtest";

/// What a reply carries beyond its sender and body.
struct Reply<'a> {
    from: &'a str,
    message_id: &'a str,
    subject: &'a str,
    body: &'a str,
    /// Extra header lines (`In-Reply-To: <…>`, `References: <…>`).
    threading: Vec<String>,
    /// Sign it as the vendor's domain, then alter the body: the signature
    /// no longer verifies.
    tamper: bool,
    /// Carry no DKIM signature at all.
    unsigned: bool,
}

fn build_reply(reply: &Reply<'_>) -> Vec<u8> {
    let mut headers = vec![
        format!("From: Vendor <{}>", reply.from),
        format!("To: Procurement <{BOT_EMAIL}>"),
        format!("Subject: {}", reply.subject),
        format!("Message-ID: <{}>", reply.message_id),
        "Date: Fri, 11 Jul 2003 21:00:37 -0700".to_string(),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
    ];
    headers.extend(reply.threading.iter().cloned());
    let raw_email = format!("{}\r\n\r\n{}\r\n", headers.join("\r\n"), reply.body);
    if reply.unsigned {
        return raw_email.into_bytes();
    }
    let private_key = DkimPrivateKey::Rsa(
        rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
            .expect("parse test PKCS#8 key"),
    );
    let parsed = mailparse::parse_mail(raw_email.as_bytes()).expect("parse pre-sign");
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let mut signed_headers = vec!["from", "to", "subject", "date", "message-id"];
    if reply.threading.iter().any(|h| h.starts_with("In-Reply-To")) {
        signed_headers.push("in-reply-to");
    }
    if reply.threading.iter().any(|h| h.starts_with("References")) {
        signed_headers.push("references");
    }
    let signature = cfdkim::SignerBuilder::new()
        .with_signed_headers(&signed_headers)
        .expect("set signed headers")
        .with_selector(TEST_SELECTOR)
        .with_signing_domain(VENDOR_DOMAIN)
        .with_private_key(private_key)
        .with_logger(&logger)
        .build()
        .expect("build signer")
        .sign(&parsed)
        .expect("sign");
    let mut out = format!("{signature}\r\n{raw_email}").into_bytes();
    if reply.tamper {
        let text = String::from_utf8(out).expect("utf-8 message");
        out = text.replace(reply.body, "The body the vendor did not sign.").into_bytes();
    }
    out
}

fn in_reply_to(message_id: &str) -> String {
    format!("In-Reply-To: <{message_id}>")
}

fn references(message_id: &str) -> String {
    format!("References: <{message_id}>")
}

// ---------------------------------------------------------------------------
// Helpers for tracked threads

use ah_local_db::ScheduledTasksStore;
use ah_rest_api_contract::{
    CloseThreadRequest, EmailReplyState, EmailThreadList, EmailThreadOutcome, EmailThreadQuery,
    EmailThreadTurn, EmailThreadView, RecordReplyRequest, ScheduleFollowUpRequest, SentEmailIds,
    UpdateThreadRequest,
};
use ah_rest_server::handlers::email_threads::{
    close_email_thread, delete_email_thread_follow_up, get_email_thread, list_email_threads,
    put_email_thread_follow_up, record_email_thread_reply, update_email_thread,
};

/// An instant `seconds` from now, as an RFC 3339 string in a +02:00 zone (the
/// offset is the caller's; the server stores the UTC instant it names).
fn in_seconds(seconds: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(seconds))
        .with_timezone(&chrono::FixedOffset::east_opt(2 * 3600).unwrap())
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

const REMINDER_TEXT: &str = "Dear dealer, a quick reminder about our quote request.";

impl Harness {
    fn tasks(&self) -> ScheduledTasksStore<'_> {
        ScheduledTasksStore::for_database(self.state.db.as_ref(), &self.tenant)
    }

    async fn thread(&self, caller: &Caller, id: &str) -> Result<EmailThreadView, ServerError> {
        self.thread_in(&self.tenant, caller, id).await
    }

    async fn thread_in(
        &self,
        tenant: &TenantContext,
        caller: &Caller,
        id: &str,
    ) -> Result<EmailThreadView, ServerError> {
        get_email_thread(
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

    async fn threads(
        &self,
        caller: &Caller,
        query: EmailThreadQuery,
    ) -> Result<EmailThreadList, ServerError> {
        list_email_threads(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            axum::extract::Query(query),
        )
        .await
        .map(|json| json.0)
    }

    async fn set_follow_up(
        &self,
        caller: &Caller,
        id: &str,
        at: &str,
        text: Option<&str>,
    ) -> Result<EmailThreadView, ServerError> {
        put_email_thread_follow_up(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            Json(ScheduleFollowUpRequest {
                at: at.to_string(),
                reminder_text: text.map(str::to_string),
            }),
        )
        .await
        .map(|json| json.0)
    }

    async fn cancel_follow_up(
        &self,
        caller: &Caller,
        id: &str,
    ) -> Result<EmailThreadView, ServerError> {
        delete_email_thread_follow_up(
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

    async fn record_summary(
        &self,
        caller: &Caller,
        id: &str,
        message_id: &str,
        summary: &str,
    ) -> Result<EmailThreadView, ServerError> {
        record_email_thread_reply(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path((id.to_string(), message_id.to_string())),
            Json(RecordReplyRequest {
                summary: summary.to_string(),
            }),
        )
        .await
        .map(|json| json.0)
    }

    async fn close(
        &self,
        caller: &Caller,
        id: &str,
        outcome: EmailThreadOutcome,
    ) -> Result<EmailThreadView, ServerError> {
        close_email_thread(
            Extension(self.tenant.clone()),
            Extension(caller.principal()),
            Extension(AuthenticatedTenantPrincipal::default()),
            caller.sdk(),
            State(self.state.clone()),
            Path(id.to_string()),
            Json(CloseThreadRequest {
                outcome,
                note: Some("closed by the test".to_string()),
            }),
        )
        .await
        .map(|json| json.0)
    }

    /// The agent starts a thread with the dealer, a person approves it and it
    /// is sent. Returns its ids.
    async fn thread_with_dealer(&self) -> SentEmailIds {
        let started = self.agent_writes(DEALER).await;
        self.approve(&started.request_id, None).await;
        let sent = self.deliver(&self.agent, &started.request_id).await.expect("deliver");
        assert_eq!(sent.state, FirstEmailState::Sent);
        sent.sent.expect("the sent message's ids")
    }

    /// The dealer answers the thread, signed as its domain.
    async fn dealer_replies(&self, sent: &SentEmailIds, message_id: &str, body: &str) {
        let raw = build_reply(&Reply {
            from: DEALER,
            message_id,
            subject: "Re: Quote request for ten servers",
            body,
            threading: vec![in_reply_to(&sent.message_id), references(&sent.thread_id)],
            tamper: false,
            unsigned: false,
        });
        self.mailpit
            .inject_raw(DEALER, BOT_EMAIL, &raw)
            .await
            .expect("inject the reply");
    }

    /// Wait until the thread is on `turn`.
    async fn wait_turn(&self, id: &str, turn: EmailThreadTurn) -> EmailThreadView {
        let mut last = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Ok(view) = self.thread(&Caller::Person, id).await {
                if view.turn == turn {
                    return view;
                }
                last = Some(view);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the thread never reached {turn:?}: {last:?}");
    }

    /// A Runner over this server's database that fires due follow-ups through
    /// the server's own dispatcher, as the server runs it. Stop it with the
    /// returned sender.
    fn start_runner(
        &self,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let handler: Arc<dyn ah_scheduled_tasks_runtime::fire_dispatcher::SystemTaskHandler> =
            Arc::new(
                ah_rest_server::scheduled_task_system_handlers::EmailFollowUpHandler::new(
                    self.state.clone(),
                ),
            );
        let dispatcher =
            ah_rest_server::scheduled_launch::AdmittingFireDispatcher::new(self.state.clone())
                .with_system_task_handler(handler);
        let (runner, handle) = ah_scheduled_tasks_runtime::Runner::new(
            self.state.background_db.pool().clone(),
            ah_scheduled_tasks_runtime::SystemClock,
            dispatcher,
            ah_scheduled_tasks_runtime::RunnerConfig {
                poll_interval: Duration::from_millis(100),
                log_tag: Some("correspondence-test".to_string()),
                misfire_lateness_threshold_secs: None,
                ..Default::default()
            },
        );
        let _keep = handle.wakeup_tx;
        let join = tokio::spawn(async move {
            let _keep = _keep;
            let _ = runner.run().await;
        });
        (handle.shutdown_tx, join)
    }
}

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

// ---------------------------------------------------------------------------
// 1. correspondence_reply_cancels_follow_up

#[tokio::test(flavor = "multi_thread")]
async fn correspondence_reply_cancels_follow_up() {
    let mut log = FailureLog::new("email-correspondence", "reply-cancels-follow-up");
    let h = Harness::start(true).await;
    let sent = h.thread_with_dealer().await;

    // The thread is recorded when the agent's message left: whose turn, who to,
    // what was asked.
    let view = h.thread(&h.agent, &sent.thread_id).await.expect("the owner reads its thread");
    log.record(format_args!("after the send: {view:?}"));
    assert_eq!(view.id, sent.thread_id);
    assert_eq!(view.counterparty, DEALER);
    assert_eq!(view.subject, SUBJECT);
    assert_eq!(
        view.asked, SUBJECT,
        "what was asked defaults to the subject"
    );
    assert_eq!(view.turn, EmailThreadTurn::Them);
    assert_eq!(view.new_replies, 0);
    assert!(view.follow_up.is_none());
    assert!(!view.needs_attention);
    assert_eq!(view.owner.kind, "session");
    assert_eq!(view.owner.id, h.session);

    // The agent sets a follow-up: a one-shot scheduled task with the `at`
    // trigger, due at the instant it named.
    let at = in_seconds(3 * 24 * 3600);
    let view = h
        .set_follow_up(&h.agent, &sent.thread_id, &at, Some(REMINDER_TEXT))
        .await
        .expect("set the follow-up");
    let follow_up = view.follow_up.clone().expect("the thread shows its follow-up");
    let task = h
        .tasks()
        .get_task(DEFAULT_TENANT_ID, &follow_up.task_id)
        .await
        .unwrap()
        .unwrap();
    log.record(format_args!("follow-up task: {task:?}"));
    let due = chrono::DateTime::parse_from_rfc3339(&at).unwrap().with_timezone(&chrono::Utc);
    assert_eq!(
        task.schedule.trigger,
        ah_domain_types::scheduled_task::ScheduleTrigger::At { at: due }
    );
    assert_eq!(task.next_fire_at, Some(due));
    assert_eq!(
        task.status,
        ah_domain_types::scheduled_task::ScheduledTaskStatus::Enabled
    );
    assert_eq!(follow_up.reminder_text.as_deref(), Some(REMINDER_TEXT));

    // The dealer answers. The poll loop dispatches it to the owning session
    // (AQ1) and records it on the thread.
    h.dealer_replies(
        &sent,
        "dealer-answer-1@example.test",
        "We can quote ten units at the usual terms.",
    )
    .await;
    let view = h.wait_turn(&sent.thread_id, EmailThreadTurn::Us).await;
    log.record(format_args!("after the reply: {view:?}"));
    assert!(view.needs_attention, "a reply to act on needs attention");
    assert_eq!(view.new_replies, 1, "one new reply");
    assert!(
        view.follow_up.is_none(),
        "the reply cancelled the follow-up"
    );
    assert_eq!(view.replies.len(), 1);
    assert_eq!(view.replies[0].state, EmailReplyState::New);
    assert_eq!(view.replies[0].message_id, "dealer-answer-1@example.test");
    assert_eq!(view.replies[0].from, DEALER);
    assert!(view.replies[0].excerpt.contains("quote ten units"));

    // Its scheduled task is deleted: not listed, and soft-deleted in the store.
    let task = h
        .tasks()
        .get_task(DEFAULT_TENANT_ID, &follow_up.task_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        task.status,
        ah_domain_types::scheduled_task::ScheduledTaskStatus::Disabled,
        "the reply deleted the follow-up task"
    );
    let listed = h.tasks().list_tasks(DEFAULT_TENANT_ID, false).await.unwrap();
    assert!(
        listed.iter().all(|task| task.id != follow_up.task_id),
        "{listed:?}"
    );

    // A task that outlived its deletion prepares nothing: the thread no longer
    // names it, and it is not the thread's turn to wait.
    let outcome =
        ah_rest_server::email_correspondence::on_follow_up_due(&h.state, &task, &sent.thread_id)
            .await
            .expect("the stale fire is answered");
    assert!(
        matches!(
            outcome,
            ah_rest_server::email_correspondence::FollowUpOutcome::Skipped(_)
        ),
        "{outcome:?}"
    );
    let view = h.thread(&Caller::Person, &sent.thread_id).await.unwrap();
    assert!(view.reminder.is_none(), "no reminder was prepared");
    assert_eq!(
        h.outbox().await.len(),
        1,
        "only the first message was ever sent"
    );

    // A follow-up has no meaning on a thread that waits on us.
    let again = h.set_follow_up(&h.agent, &sent.thread_id, &in_seconds(3600), None).await;
    assert!(matches!(again, Err(ServerError::Conflict(_))), "{again:?}");
}

// ---------------------------------------------------------------------------
// 2. correspondence_overdue_follow_up_prepares_reminder

#[tokio::test(flavor = "multi_thread")]
async fn correspondence_overdue_follow_up_prepares_reminder() {
    let mut log = FailureLog::new("email-correspondence", "overdue-reminder");
    let h = Harness::start(false).await;
    let sent = h.thread_with_dealer().await;
    h.wait_for("the first message in Mailpit", || async {
        h.outbox().await.len() == 1
    })
    .await;

    // The follow-up is due in a moment and no reply comes. A Runner fires it.
    let view = h
        .set_follow_up(
            &h.agent,
            &sent.thread_id,
            &in_seconds(2),
            Some(REMINDER_TEXT),
        )
        .await
        .expect("set the follow-up");
    let task_id = view.follow_up.expect("pending follow-up").task_id;
    let (stop, runner) = h.start_runner();
    let mut waited = None;
    for _ in 0..300 {
        let view = h.thread(&Caller::Person, &sent.thread_id).await.unwrap();
        if view.reminder.is_some() {
            waited = Some(view);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let view = waited.expect("a reminder was prepared when the follow-up passed");
    log.record(format_args!("after the fire: {view:?}"));

    // The session holds no messaging capability: the reminder waits on an
    // approval request, and nothing was sent.
    let reminder = view.reminder.clone().unwrap();
    assert_eq!(reminder.state, FirstEmailState::AwaitingApproval);
    assert_eq!(reminder.text.as_deref(), Some(REMINDER_TEXT));
    assert!(
        view.needs_attention,
        "a reminder waiting on a decision needs attention"
    );
    assert_eq!(view.turn, EmailThreadTurn::Them);
    assert!(view.follow_up.is_none(), "the follow-up is spent");
    settle().await;
    assert_eq!(
        h.outbox().await.len(),
        1,
        "nothing is sent before the approval"
    );
    let status = h
        .status_as(&h.tenant, &Caller::Person, &reminder.request_id)
        .await
        .expect("the reminder's request");
    assert_eq!(status.approval.category, "publication.approve");
    assert_eq!(status.approval.step.counterparty.as_deref(), Some(DEALER));
    assert_eq!(status.approval.step.text.as_deref(), Some(REMINDER_TEXT));
    assert_eq!(
        status.approval.session_id.as_deref(),
        Some(h.session.as_str())
    );
    assert!(status.approval.covered_by.is_none(), "no grant covered it");
    assert_eq!(status.subject, "Re: Quote request for ten servers");

    // The fired task ended completed, once, with the request on its run.
    let task = h.tasks().get_task(DEFAULT_TENANT_ID, &task_id).await.unwrap().unwrap();
    assert_eq!(
        task.status,
        ah_domain_types::scheduled_task::ScheduledTaskStatus::Completed
    );
    let runs = h.tasks().list_runs(DEFAULT_TENANT_ID, &task_id, 10).await.unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        runs[0]
            .metadata_json
            .as_ref()
            .is_some_and(|m| m.to_string().contains(&reminder.request_id)),
        "{:?}",
        runs[0].metadata_json
    );

    // A person approves it with an edit: the server sends it, in the thread,
    // once, and the session is told not to send it again.
    let edited = "Dear dealer, may we have your quote by Friday?";
    h.approve(&reminder.request_id, Some(edited)).await;
    h.wait_for("the reminder in Mailpit", || async {
        h.outbox().await.len() == 2
    })
    .await;
    settle().await;
    assert_eq!(h.outbox().await.len(), 2, "sent once");
    let message = h
        .outbox()
        .await
        .into_iter()
        .find(|message| message.message_id != sent.message_id)
        .expect("the reminder");
    assert_eq!(message.to[0].address, DEALER);
    assert_eq!(message.subject, "Re: Quote request for ten servers");
    let raw = String::from_utf8(h.mailpit.get_raw(&message.id).await.unwrap()).unwrap();
    assert!(raw.contains(edited), "{raw}");
    assert!(
        raw.contains(&format!("In-Reply-To: <{}>", sent.message_id)),
        "the reminder replies to the message it follows up: {raw}"
    );
    let view = h.thread(&Caller::Person, &sent.thread_id).await.unwrap();
    assert_eq!(view.reminder.as_ref().unwrap().state, FirstEmailState::Sent);
    assert_eq!(
        view.turn,
        EmailThreadTurn::Them,
        "we wait for their answer again"
    );
    assert!(!view.needs_attention);
    let told = h.controller.injected_for(&h.session);
    assert!(
        told.iter().any(|message| message.contains("Do not send it again")),
        "the session is told the server sent it: {told:?}"
    );
    // The thread is the same one: the reminder joined it.
    let all = h.threads(&Caller::Person, EmailThreadQuery::default()).await.unwrap();
    assert_eq!(all.total, 1, "{all:?}");

    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), runner).await;
}

/// With a standing grant that covers the message, the reminder needs no person.
#[tokio::test(flavor = "multi_thread")]
async fn correspondence_reminder_covered_by_a_grant_is_sent_without_a_person() {
    let mut log = FailureLog::new("email-correspondence", "reminder-grant");
    let h = Harness::start(false).await;
    h.operator_policy().await;
    let sent = h.thread_with_dealer().await;
    h.grant_to_session(grant(Capability::MessageNew, 0, &[])).await;
    let view = h
        .set_follow_up(
            &h.agent,
            &sent.thread_id,
            &in_seconds(60),
            Some(REMINDER_TEXT),
        )
        .await
        .expect("set the follow-up");
    let task_id = view.follow_up.unwrap().task_id;
    let task = h.tasks().get_task(DEFAULT_TENANT_ID, &task_id).await.unwrap().unwrap();
    let outcome =
        ah_rest_server::email_correspondence::on_follow_up_due(&h.state, &task, &sent.thread_id)
            .await
            .expect("the follow-up fires");
    log.record(format_args!("outcome: {outcome:?}"));
    assert!(
        matches!(
            outcome,
            ah_rest_server::email_correspondence::FollowUpOutcome::Prepared {
                state: FirstEmailState::Sent,
                ..
            }
        ),
        "{outcome:?}"
    );
    h.wait_for("the reminder in Mailpit", || async {
        h.outbox().await.len() == 2
    })
    .await;
    let view = h.thread(&Caller::Person, &sent.thread_id).await.unwrap();
    let reminder = view.reminder.expect("the reminder");
    assert_eq!(reminder.state, FirstEmailState::Sent);
    let status = h.status_as(&h.tenant, &Caller::Person, &reminder.request_id).await.unwrap();
    assert!(status.approval.covered_by.is_some(), "the grant covered it");
}

/// A reply that arrives while the reminder waits for a decision makes it
/// stale: the request is withdrawn and approving it later sends nothing.
#[tokio::test(flavor = "multi_thread")]
async fn correspondence_reply_withdraws_a_reminder_waiting_on_approval() {
    let mut log = FailureLog::new("email-correspondence", "reply-withdraws-reminder");
    let h = Harness::start(true).await;
    let sent = h.thread_with_dealer().await;
    let view = h
        .set_follow_up(&h.agent, &sent.thread_id, &in_seconds(60), None)
        .await
        .expect("set the follow-up");
    let task = h
        .tasks()
        .get_task(DEFAULT_TENANT_ID, &view.follow_up.unwrap().task_id)
        .await
        .unwrap()
        .unwrap();
    ah_rest_server::email_correspondence::on_follow_up_due(&h.state, &task, &sent.thread_id)
        .await
        .expect("the follow-up fires");
    let view = h.thread(&Caller::Person, &sent.thread_id).await.unwrap();
    let reminder = view.reminder.expect("a reminder with the default text");
    assert_eq!(reminder.state, FirstEmailState::AwaitingApproval);
    assert!(
        reminder.text.as_deref().is_some_and(|text| text.contains(SUBJECT)),
        "the default text names what was asked: {reminder:?}"
    );

    h.dealer_replies(
        &sent,
        "dealer-late-answer@example.test",
        "Sorry for the delay: yes.",
    )
    .await;
    let view = h.wait_turn(&sent.thread_id, EmailThreadTurn::Us).await;
    log.record(format_args!("after the reply: {view:?}"));
    assert_eq!(
        view.reminder.as_ref().unwrap().state,
        FirstEmailState::Withdrawn
    );
    let late = h
        .decide(
            &reminder.request_id,
            ApprovalDecisionRequest {
                decision: ApprovalVerdict::Approve,
                edited_text: None,
                reason: None,
            },
        )
        .await;
    assert!(
        late.is_err(),
        "a withdrawn request cannot be approved: {late:?}"
    );
    settle().await;
    assert_eq!(h.outbox().await.len(), 1, "no reminder went out");
}

// ---------------------------------------------------------------------------
// 3. correspondence_reply_new_until_recorded

#[tokio::test(flavor = "multi_thread")]
async fn correspondence_reply_new_until_recorded() {
    let mut log = FailureLog::new("email-correspondence", "reply-new-until-recorded");
    let directory = tempfile::tempdir().expect("database directory");
    let database = directory.path().join("ah.sqlite").display().to_string();
    let h = Harness::start_on(true, &database).await;
    let sent = h.thread_with_dealer().await;
    h.dealer_replies(
        &sent,
        "dealer-answer-2@example.test",
        "Quote: 41,000 for ten units, net 30.",
    )
    .await;
    let view = h.wait_turn(&sent.thread_id, EmailThreadTurn::Us).await;
    assert_eq!(view.new_replies, 1);

    // A restart: a second server over the same database still shows the reply
    // as new, with no summary. (The first is shut down: its mailbox poll stops.)
    let first_state = h.state.clone();
    drop(h);
    let restarted = reboot(&database).await;
    let view = restarted
        .thread(&Caller::Person, &sent.thread_id)
        .await
        .expect("after a restart");
    log.record(format_args!("after the restart: {view:?}"));
    assert_eq!(
        view.new_replies, 1,
        "the reply is still new after a restart"
    );
    assert_eq!(view.replies[0].state, EmailReplyState::New);
    assert!(view.replies[0].summary.is_none());
    assert_eq!(view.turn, EmailThreadTurn::Us);

    // The same message delivered again (the poll did not mark it read) changes
    // nothing: still one reply, still new.
    let parsed = reply_of(&view.replies[0].message_id, "again");
    let receipt = AgentThreads::for_state(&restarted.state)
        .receive_reply(&restarted.install, &sent.thread_id, &parsed)
        .await
        .expect("redelivery");
    assert_eq!(receipt, ah_local_db::ReplyReceipt::Duplicate);

    // Recording what it says stores the summary; nothing else about it moves.
    let summary = "Quoted 41,000 for ten units, payment net 30; delivery not stated.";
    let recorded = restarted
        .record_summary(
            &Caller::Person,
            &sent.thread_id,
            &view.replies[0].message_id,
            summary,
        )
        .await
        .expect("record the summary");
    assert_eq!(recorded.new_replies, 0);
    assert_eq!(recorded.replies[0].state, EmailReplyState::Recorded);
    assert_eq!(recorded.replies[0].summary.as_deref(), Some(summary));
    assert!(recorded.replies[0].recorded_at.is_some());
    assert_eq!(
        recorded.turn,
        EmailThreadTurn::Us,
        "recording does not answer the reply"
    );

    // After another restart it is shown with that summary and no longer new;
    // redelivering the message does not make it new again.
    drop(restarted);
    drop(first_state);
    let again = reboot(&database).await;
    let receipt = AgentThreads::for_state(&again.state)
        .receive_reply(&again.install, &sent.thread_id, &parsed)
        .await
        .expect("redelivery after recording");
    assert_eq!(receipt, ah_local_db::ReplyReceipt::Duplicate);
    let view = again.thread(&Caller::Person, &sent.thread_id).await.unwrap();
    log.record(format_args!("after the second restart: {view:?}"));
    assert_eq!(view.new_replies, 0);
    assert_eq!(view.replies[0].state, EmailReplyState::Recorded);
    assert_eq!(view.replies[0].summary.as_deref(), Some(summary));
    let listed = again
        .threads(
            &Caller::Person,
            EmailThreadQuery {
                turn: Some(EmailThreadTurn::Us),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.total, 1);
    assert_eq!(listed.items[0].new_replies, 0);

    // Bad input is refused and changes nothing.
    for bad in ["", "   ", "x\0y"] {
        let refused = again
            .record_summary(
                &Caller::Person,
                &sent.thread_id,
                &view.replies[0].message_id,
                bad,
            )
            .await;
        assert!(
            matches!(refused, Err(ServerError::BadRequest(_))),
            "{bad:?}: {refused:?}"
        );
    }
    let too_long = "s".repeat(ah_rest_api_contract::MAX_REPLY_SUMMARY_CHARS + 1);
    let refused = again
        .record_summary(
            &Caller::Person,
            &sent.thread_id,
            &view.replies[0].message_id,
            &too_long,
        )
        .await;
    assert!(
        matches!(refused, Err(ServerError::BadRequest(_))),
        "{refused:?}"
    );
    let unknown = again
        .record_summary(
            &Caller::Person,
            &sent.thread_id,
            "no-such-reply@example.test",
            "x",
        )
        .await;
    assert!(
        matches!(unknown, Err(ServerError::NotFound(_))),
        "{unknown:?}"
    );
}

/// The reply a redelivery carries.
fn reply_of(message_id: &str, body: &str) -> ah_bot_manager::adapters::email::mime::ParsedEmail {
    ah_bot_manager::adapters::email::mime::ParsedEmail {
        message_id: format!("<{message_id}>"),
        in_reply_to: None,
        references: Vec::new(),
        from: DEALER.to_string(),
        to: vec![BOT_EMAIL.to_string()],
        cc: Vec::new(),
        subject: "Re: Quote request".to_string(),
        text_body: body.to_string(),
        html_body: None,
        date: String::new(),
        report_text: String::new(),
    }
}

/// A second server over the database `database` (a restart): no mailbox poll,
/// the person's authority as in the first.
async fn reboot(database: &str) -> Harness {
    Harness::start_over(false, database, false).await
}

// ---------------------------------------------------------------------------
// Beyond the entries

/// The sections run as functions of their own, each boxed: a test thread's
/// stack is small, and one function holding every handler call in a debug
/// build overflows it.
#[tokio::test(flavor = "multi_thread")]
async fn correspondence_input_is_validated_and_threads_are_scoped() {
    let mut log = FailureLog::new("email-correspondence", "validation-and-scope");
    let h = Harness::start(true).await;
    let sent = h.thread_with_dealer().await;
    Box::pin(follow_up_input(&h, &sent)).await;
    Box::pin(scope_and_asked(&h, &sent)).await;
    Box::pin(close_and_reopen(&h, &sent, &mut log)).await;
}

async fn follow_up_input(h: &Harness, sent: &SentEmailIds) {
    let id = sent.thread_id.clone();

    // Follow-up instants: explicit offset, in the future, bounded; the text is
    // bounded and free of control characters.
    let past = (chrono::Utc::now() - chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let far = (chrono::Utc::now() + chrono::Duration::days(400))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for (at, text) in [
        (past.as_str(), None),
        (far.as_str(), None),
        ("2030-01-01T09:00:00", None),
        ("soon", None),
        ("", None),
    ] {
        let refused = h.set_follow_up(&h.agent, &id, at, text).await;
        assert!(
            matches!(refused, Err(ServerError::BadRequest(_))),
            "{at:?}: {refused:?}"
        );
    }
    for text in [
        "",
        "   ",
        "a\0b",
        &"t".repeat(ah_rest_api_contract::MAX_EMAIL_TEXT_BYTES + 1),
    ] {
        let refused = h.set_follow_up(&h.agent, &id, &in_seconds(3600), Some(text)).await;
        assert!(
            matches!(refused, Err(ServerError::BadRequest(_))),
            "{refused:?}"
        );
    }
    let none = h.thread(&Caller::Person, &id).await.unwrap();
    assert!(none.follow_up.is_none(), "a refused follow-up left none");
    assert!(
        h.tasks().list_tasks(DEFAULT_TENANT_ID, false).await.unwrap().is_empty(),
        "and no scheduled task"
    );

    // A second follow-up replaces the first: one task is pending.
    let first = h.set_follow_up(&h.agent, &id, &in_seconds(7200), None).await.unwrap();
    let second = h.set_follow_up(&h.agent, &id, &in_seconds(9000), None).await.unwrap();
    assert_ne!(
        first.follow_up.unwrap().task_id,
        second.follow_up.clone().unwrap().task_id
    );
    let pending = h.tasks().list_tasks(DEFAULT_TENANT_ID, false).await.unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    // Cancelling deletes it; cancelling again is harmless.
    let cancelled = h.cancel_follow_up(&h.agent, &id).await.unwrap();
    assert!(cancelled.follow_up.is_none());
    assert!(h.tasks().list_tasks(DEFAULT_TENANT_ID, false).await.unwrap().is_empty());
    h.cancel_follow_up(&h.agent, &id).await.expect("idempotent");
}

async fn scope_and_asked(h: &Harness, sent: &SentEmailIds) {
    let id = sent.thread_id.clone();

    // What was asked can be set, bounded.
    let patched = update_email_thread(
        Extension(h.tenant.clone()),
        Extension(Caller::Person.principal()),
        Extension(AuthenticatedTenantPrincipal::default()),
        None,
        State(h.state.clone()),
        Path(id.clone()),
        Json(UpdateThreadRequest {
            asked: Some("A quote for ten servers delivered to Rotterdam".to_string()),
        }),
    )
    .await
    .expect("set what was asked")
    .0;
    assert_eq!(
        patched.asked,
        "A quote for ten servers delivered to Rotterdam"
    );

    // Scope: another organization sees nothing; an agent that does not own the
    // thread cannot tell it exists; a person sees it.
    let other = TenantContext::new(TenantId::new(OTHER_ORG).unwrap());
    let foreign = h.thread_in(&other, &Caller::Person, &id).await;
    assert!(
        matches!(foreign, Err(ServerError::NotFound(_))),
        "{foreign:?}"
    );
    let stranger = h.thread(&Caller::JwtAgent, &id).await;
    assert!(
        matches!(stranger, Err(ServerError::NotFound(_))),
        "{stranger:?}"
    );
    let stranger_close = h.close(&Caller::JwtAgent, &id, EmailThreadOutcome::Other).await;
    assert!(
        matches!(stranger_close, Err(ServerError::NotFound(_))),
        "{stranger_close:?}"
    );
    assert_eq!(
        h.threads(&Caller::JwtAgent, Default::default()).await.unwrap().total,
        0
    );
    assert_eq!(
        h.threads(&Caller::Person, Default::default()).await.unwrap().total,
        1
    );
    assert_eq!(
        h.threads(&h.agent, Default::default()).await.unwrap().total,
        1
    );
    let missing = h.thread(&Caller::Person, "nothing@example.test").await;
    assert!(
        matches!(missing, Err(ServerError::NotFound(_))),
        "{missing:?}"
    );
    let bad_limit = h
        .threads(
            &Caller::Person,
            EmailThreadQuery {
                limit: Some(0),
                ..Default::default()
            },
        )
        .await;
    assert!(
        matches!(bad_limit, Err(ServerError::BadRequest(_))),
        "{bad_limit:?}"
    );
}

async fn close_and_reopen(h: &Harness, sent: &SentEmailIds, log: &mut FailureLog) {
    let id = sent.thread_id.clone();

    // Closing records the outcome and deletes a pending follow-up.
    h.set_follow_up(&h.agent, &id, &in_seconds(7200), None).await.unwrap();
    let closed = h.close(&h.agent, &id, EmailThreadOutcome::Refusal).await.unwrap();
    log.record(format_args!("closed: {closed:?}"));
    assert_eq!(closed.turn, EmailThreadTurn::Closed);
    assert_eq!(closed.outcome, Some(EmailThreadOutcome::Refusal));
    assert!(closed.follow_up.is_none());
    assert!(h.tasks().list_tasks(DEFAULT_TENANT_ID, false).await.unwrap().is_empty());
    let on_closed = h.set_follow_up(&h.agent, &id, &in_seconds(3600), None).await;
    assert!(
        matches!(on_closed, Err(ServerError::Conflict(_))),
        "{on_closed:?}"
    );

    // A reply reopens a closed thread on our turn (and clears the outcome).
    h.dealer_replies(
        sent,
        "dealer-after-close@example.test",
        "Actually, we can do it.",
    )
    .await;
    let reopened = h.wait_turn(&id, EmailThreadTurn::Us).await;
    assert!(reopened.outcome.is_none());
    assert_eq!(reopened.new_replies, 1);

    // The store keeps the thread under its own organization only.
    let mut tx = h.state.db.begin_tenant_tx(OTHER_ORG).await.unwrap();
    let theirs = ah_local_db::EmailThreads::get(tx.as_mut(), OTHER_ORG, &id).await.unwrap();
    tx.commit().await.unwrap();
    assert!(theirs.is_none());
}
