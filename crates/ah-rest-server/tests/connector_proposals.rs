// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Write-gated connector tool proposals over the REST handlers
//! (`specs/Department-SaaS-Connectors.md` §"Read-Only Default vs. Write-Gated
//! Tool Policies", milestone M3 of
//! `milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`).
//!
//! What is real: the handlers, the server state over a real (in-memory)
//! database, the Extension store on disk (`$AH_HOME/extensions`), the
//! workspace and its org configuration (`.agents/config.toml`, resolved by the
//! production org resolver), the proposal store in that database, the
//! connector proposal directory with its approver credential and the
//! artifacts on a real filesystem, and the shared operation executor's HTTP
//! effect path.
//!
//! What is a test double, and why:
//!
//! - **The external connector is a local stub MCP server** ([`StubMcpServer`]):
//!   the claims under test are about the connector's side of the boundary (a
//!   held call never reaches it, an approved one reaches it exactly once under
//!   the proposal id as idempotency key, a lost answer is recovered only as the
//!   registration allows), and only a listener that records what arrives can
//!   show that. It honours `Idempotency-Key` as a receiver that offers one does.
//! - **The person's UI credentials are minted in process** (`UiAuth::mint`),
//!   as the daemon's control socket mints them for an unsandboxed peer: the
//!   claim under test is what the server accepts on a decision; the control
//!   socket's refusal of a sandboxed peer is
//!   `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`
//!   (`crates/ah-cli/tests/daemon_rest.rs`), which also proves the browser's
//!   copy of the WebUI's cookie unreadable there. The WebUI session is the
//!   real one-time login exchange over HTTP.
//! - **The notification router is a recorder**, as in the moderated-driving
//!   tests: the notification store and its sinks are another subsystem's; the
//!   claim here is that the right `DraftApproval` notices are handed to the
//!   router the server publishes through.
//!
//! The signed-in principal a decision carries is handed to the handler as the
//! `RequestPrincipal` extension the authentication middleware inserts after it
//! verifies a JWT. No server that serves proposals reaches that branch today
//! (a multi-tenant server answers `404` to proposals, and single-user mode
//! carries no JWT principal), so the M7b identity-chain tests drive it the
//! only way it can be driven: the real handler on a single-user server's
//! state, with the principal set as the middleware would set it. The chat
//! bindings those tests resolve through are real rows written to the server's
//! own database with `ah_bot_manager::ChatBindingStore`, the store the bot
//! manager writes when a person binds a chat account.
//!
//! The capability policy a test sets is written to the server's database
//! through the policy store (`seed_policy`), not through
//! `PUT /api/v1/capability-policy`: that route's person credential,
//! `org.change` and confirmation are its own claims (`approval_requests.rs`).
//! The record is the real one, and the proposal route reads it with the
//! server's own resolution.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_extensions::test_support::{CMS_PUBLISHER_TOML, STRIPE_FINANCE_TOML, StubMcpServer};
use ah_notification_routing::{
    NewNotification, Notification, NotificationKind, NotificationRecipient, NotificationRouter,
    NotificationState, ResolvedNotification, RouterError,
};
use ah_rest_api_contract::{
    CapabilityPolicyBody, CapabilityPolicyDocument, CreateProposalRequest, CreateProposalResponse,
    DecideProposalRequest, PolicyScope, Proposal, ProposalStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::error::ServerError;
use ah_rest_server::handlers::proposals::{
    APPROVER_HEADER, ProposalListQuery, approve_proposal, create_proposal, get_proposal,
    initialize_approver_credential, list_proposals, read_approver_token, reject_proposal,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::operation_registry::{
    ActionMethod, DEFAULT_MAX_RESPONSE_BYTES, RegisteredIntegrationAction,
};
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use failure_log::FailureLog;
use serde_json::{Value, json};

const ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "finance_lead"
grants = ["spend.approve"]

[[roles]]
id = "marketing_lead"
grants = ["publication.approve"]

[[roles]]
id = "intern"
grants = ["task.create"]

[[people]]
id = "ana"
roles = ["finance_lead"]
ah_user_ids = ["acct-ana"]

[[people]]
id = "zed"
roles = ["founder"]
ah_user_ids = ["acct-zed"]

[[people]]
id = "mia"
roles = ["marketing_lead"]
ah_user_ids = ["acct-mia"]

[[people]]
id = "ian"
roles = ["intern"]
ah_user_ids = ["acct-ian"]

[escalation]
"spend.approve" = ["finance_lead", "founder"]
"publication.approve" = ["marketing_lead", "founder"]
default = ["founder"]

[spend]
finance_lead = { monthly_usd = 200 }
founder = { monthly_usd = "unlimited" }
"#;

/// Records every notification the server publishes.
#[derive(Default)]
struct RecordingRouter {
    published: Mutex<Vec<NewNotification>>,
}

impl RecordingRouter {
    fn all(&self) -> Vec<NewNotification> {
        self.published.lock().unwrap().clone()
    }
}

#[async_trait]
impl NotificationRouter for RecordingRouter {
    async fn publish(&self, notif: NewNotification) -> Result<Notification, RouterError> {
        self.published.lock().unwrap().push(notif.clone());
        Ok(Notification {
            id: uuid::Uuid::new_v4(),
            org_id: "tenant".to_string(),
            recipient: notif.recipient,
            kind: notif.kind,
            urgency: notif.urgency,
            source: notif.source,
            trust: ah_notification_routing::model::Trust::External,
            payload: notif.payload,
            expect_response: notif.expect_response,
            response_schema: notif.response_schema,
            state: NotificationState::Completed,
            created_at: chrono::Utc::now(),
            expires_at: notif.expires_at,
            completed_at: Some(chrono::Utc::now()),
            correlation_id: notif.correlation_id,
            idempotency_key: notif.idempotency_key,
        })
    }

    async fn publish_and_await(
        &self,
        _notif: NewNotification,
    ) -> Result<ResolvedNotification, RouterError> {
        Err(RouterError::Cancelled("not used by proposals".to_string()))
    }
}

/// Restores `AH_HOME` when dropped.
struct HomeGuard(Option<std::ffi::OsString>);

impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY-free on purpose: the tests holding this guard are serialized on
        // the `env` key, so nothing reads the variable concurrently.
        match self.0.take() {
            Some(previous) => unsafe { std::env::set_var("AH_HOME", previous) },
            None => unsafe { std::env::remove_var("AH_HOME") },
        }
    }
}

struct Fixture {
    /// The test's own log (`target/test-logs/connector_proposals/`): the
    /// fixture's paths, every proposal step the test takes, and, when the
    /// test fails, what reached the connector and the router. Its path is
    /// printed only on failure.
    log: Mutex<FailureLog>,
    _home: tempfile::TempDir,
    _guard: HomeGuard,
    workspace: tempfile::TempDir,
    state_dir: tempfile::TempDir,
    stub: StubMcpServer,
    router: Arc<RecordingRouter>,
}

impl Fixture {
    /// Append one line to the test's log.
    fn note(&self, args: std::fmt::Arguments<'_>) {
        // A poisoned lock only means an earlier note panicked mid-write; the
        // log is still worth appending to.
        let mut log = self.log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        log.record(args);
    }
}

impl Drop for Fixture {
    /// On failure, record the connector's and the router's view of the test
    /// before the log reports its path (the log is dropped after this runs).
    fn drop(&mut self) {
        if std::thread::panicking() {
            let calls = self.stub.calls();
            let notices = self.router.published.lock().map(|n| n.clone()).unwrap_or_default();
            self.note(format_args!("connector calls at failure: {calls:#?}"));
            self.note(format_args!("notifications at failure: {notices:#?}"));
        }
    }
}

fn action_for(url: &str, idempotent: bool) -> RegisteredIntegrationAction {
    RegisteredIntegrationAction {
        url: url::Url::parse(url).unwrap(),
        method: ActionMethod::Post,
        headers: Default::default(),
        bearer_token_env: None,
        idempotency_key_header: Some("Idempotency-Key".to_string()),
        idempotent,
        reconcile_url: None,
        timeout: Duration::from_secs(5),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        description: None,
        input_schema: None,
        output_schema: None,
    }
}

/// A home with the connector Extensions installed, a workspace (with an org
/// when `org` is given), a state directory for the connector proposal
/// directory, and a stub connector; `test` names the test's log file.
fn fixture(test: &str, org: Option<&str>) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    for (name, manifest) in [
        ("stripe-finance", STRIPE_FINANCE_TOML),
        ("cms-publisher", CMS_PUBLISHER_TOML),
    ] {
        let dir = home.path().join("extensions").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.toml"), manifest).unwrap();
    }
    let previous = std::env::var_os("AH_HOME");
    unsafe { std::env::set_var("AH_HOME", home.path()) };
    let workspace = tempfile::tempdir().unwrap();
    if let Some(org) = org {
        let config = ah_org_context::migrate_org_toml_to_config(org).expect("org migrates");
        let dir = workspace.path().join(".agents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), config).unwrap();
    }
    let fx = Fixture {
        log: Mutex::new(FailureLog::new("connector_proposals", test)),
        _home: home,
        _guard: HomeGuard(previous),
        workspace,
        state_dir: tempfile::tempdir().unwrap(),
        stub: StubMcpServer::start(),
        router: Arc::new(RecordingRouter::default()),
    };
    fx.note(format_args!(
        "AH_HOME: {}\nworkspace: {}\nstate directory: {}\nstub connector: {}\norg: {}",
        fx._home.path().display(),
        fx.workspace.path().display(),
        fx.state_dir.path().display(),
        fx.stub.url(),
        if org.is_some() {
            "restricted (ORG)"
        } else {
            "solo"
        },
    ));
    fx
}

async fn state(fx: &Fixture, actions: &[(&str, RegisteredIntegrationAction)]) -> AppState {
    let state = server_over(fx, actions, ":memory:").await;
    register_session(&state, SESSION, "running", Some(fx.workspace.path())).await;
    state
}

/// A server over the database at `database_path` (`:memory:`, or a SQLite
/// file another server may have used before: a restart).
async fn server_over(
    fx: &Fixture,
    actions: &[(&str, RegisteredIntegrationAction)],
    database_path: &str,
) -> AppState {
    let mut config = ServerConfig {
        database_path: database_path.to_string(),
        connector_proposals_dir: Some(fx.state_dir.path().join("proposals")),
        ..Default::default()
    };
    for (tool, action) in actions {
        config
            .operations
            .integration_actions
            .insert((*tool).to_string(), action.clone());
    }
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let router: Arc<dyn NotificationRouter> = fx.router.clone();
    state.suggestion_notifier = Some(router);
    state
}

/// A server over the fixture's on-disk database (created by the first call,
/// which also registers [`SESSION`]): what a reconfigured or restarted server
/// sees, the same proposals included.
async fn file_backed_state(
    fx: &Fixture,
    actions: &[(&str, RegisteredIntegrationAction)],
) -> AppState {
    let database = fx.state_dir.path().join("server.sqlite");
    let fresh = !database.exists();
    let state = server_over(fx, actions, database.to_str().expect("a UTF-8 path")).await;
    if fresh {
        register_session(&state, SESSION, "running", Some(fx.workspace.path())).await;
    }
    state
}

/// The requesting session every test proposal names: registered in the
/// server's database by [`state`] with the fixture's workspace, as a launch
/// registers its session with the daemon before the agent starts.
const SESSION: &str = "session-1";

/// Record a session row in the server's own database, the way the daemon's
/// session registry does (`ah_local_db::SessionStore::insert`).
async fn register_session(
    state: &AppState,
    id: &str,
    status: &str,
    workspace: Option<&std::path::Path>,
) {
    let mut record = ah_local_db::SessionRecord::new(id, status, "2026-11-08T00:00:00Z");
    record.workspace_path = workspace.map(|path| path.to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&state.db, &tenant())
        .insert(&record)
        .await
        .expect("session row");
}

fn mcp(fx: &Fixture) -> String {
    format!("{}/mcp", fx.stub.url())
}

fn tenant() -> ah_local_db::TenantContext {
    ah_local_db::TenantContext::default()
}

fn principal(sub: &str) -> RequestPrincipal {
    RequestPrincipal(Some(Claims {
        sub: sub.to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: vec![],
        active_team_id: None,
    }))
}

fn owner() -> RequestPrincipal {
    RequestPrincipal(None)
}

fn refund_request(arguments: Value) -> CreateProposalRequest {
    CreateProposalRequest {
        extension: "stripe-finance".to_string(),
        tool: "stripe.refunds.create".to_string(),
        arguments,
        session_id: SESSION.to_string(),
        supporting_documents: vec!["departments/finance/inbox/stripe/ch_1.json".to_string()],
    }
}

async fn create(state: &AppState, request: CreateProposalRequest) -> Result<Proposal, ServerError> {
    create_proposal(Extension(tenant()), State(state.clone()), Json(request))
        .await
        .map(|(_, Json(response))| {
            assert_eq!(response.status, "proposal_queued");
            assert_eq!(response.proposal_id, response.proposal.id);
            response.proposal
        })
}

/// The headers of the owner's own tools: what `ah proposals` sends, the approver
/// credential from the connector proposal directory (which a sandboxed agent
/// cannot read).
fn owner_headers(state: &AppState) -> HeaderMap {
    let dir = state.config.connector_proposals_dir.clone().expect("a proposal dir");
    let token = read_approver_token(&dir)
        .expect("a readable proposal directory")
        .expect("the server created the approver credential at startup");
    let mut headers = HeaderMap::new();
    headers.insert(APPROVER_HEADER, token.parse().unwrap());
    headers
}

async fn approve(
    state: &AppState,
    who: RequestPrincipal,
    id: &str,
    note: Option<&str>,
) -> Result<Proposal, ServerError> {
    approve_proposal(
        Extension(tenant()),
        Extension(who),
        State(state.clone()),
        owner_headers(state),
        Path(id.to_string()),
        Some(Json(DecideProposalRequest {
            note: note.map(str::to_string),
        })),
    )
    .await
    .map(|Json(proposal)| proposal)
}

async fn reject(
    state: &AppState,
    who: RequestPrincipal,
    id: &str,
    note: Option<&str>,
) -> Result<Proposal, ServerError> {
    reject_proposal(
        Extension(tenant()),
        Extension(who),
        State(state.clone()),
        owner_headers(state),
        Path(id.to_string()),
        Some(Json(DecideProposalRequest {
            note: note.map(str::to_string),
        })),
    )
    .await
    .map(|Json(proposal)| proposal)
}

async fn show(state: &AppState, id: &str) -> Proposal {
    get_proposal(
        Extension(tenant()),
        State(state.clone()),
        Path(id.to_string()),
    )
    .await
    .expect("get")
    .0
}

fn artifact_text(fx: &Fixture, proposal: &Proposal) -> String {
    std::fs::read_to_string(fx.workspace.path().join(&proposal.artifact_path)).expect("artifact")
}

fn refund_action(
    fx: &Fixture,
    idempotent: bool,
) -> Vec<(&'static str, RegisteredIntegrationAction)> {
    vec![("stripe.refunds.create", action_for(&mcp(fx), idempotent))]
}

// ---------------------------------------------------------------------------

/// A solo workspace: holding a refund never calls the connector; approving it
/// calls the connector exactly once, as an MCP `tools/call` with the proposal
/// id as its idempotency key; the receipt is appended to the artifact; a replay
/// (approve or reject) is refused and calls nothing.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_approved_proposal_runs_the_held_call_once_and_a_replay_is_refused() {
    let fx = fixture(
        "an_approved_proposal_runs_the_held_call_once_and_a_replay_is_refused",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;

    let held = create(
        &state,
        refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("held");
    fx.note(format_args!("held: {held:?}"));
    assert_eq!(held.status, ProposalStatus::Pending);
    assert_eq!(held.execution.state, "not_started");
    assert!(
        fx.stub.calls().is_empty(),
        "a write-gated call is never executed when held"
    );
    let before = artifact_text(&fx, &held);
    assert!(before.contains("\"charge\": \"ch_1\""), "{before}");

    let done = approve(&state, owner(), &held.id, Some("looks right")).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(done.execution.state, "executed");
    let receipt = done.execution.receipt.as_ref().expect("a receipt");
    assert_eq!(receipt.outcome, "effect_performed");
    assert_eq!(receipt.status, Some(200));
    assert_eq!(receipt.idempotency_key, held.id);
    assert_eq!(
        done.decision.as_ref().unwrap().note.as_deref(),
        Some("looks right")
    );

    // The connector saw one tools/call: the held arguments under the proposal's key.
    let calls = fx.stub.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].method, "tools/call");
    assert_eq!(calls[0].tool, "stripe.refunds.create");
    assert_eq!(
        calls[0].arguments,
        json!({ "amount_usd": 150, "charge": "ch_1" })
    );
    assert_eq!(calls[0].idempotency_key.as_deref(), Some(held.id.as_str()));
    assert_eq!(fx.stub.effect_count(), 1);

    // The artifact kept its content and gained the decision and the receipt.
    let after = artifact_text(&fx, &held);
    assert!(after.starts_with(&before));
    assert!(after.contains("## Decision") && after.contains("**approved**"));
    assert!(after.contains("## Execution receipt") && after.contains("`effect_performed`"));
    assert!(after.contains(&format!("- Idempotency key: `{}`", held.id)));

    // Duplicate replay is refused and calls nothing; so is a late rejection.
    assert!(matches!(
        approve(&state, owner(), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));
    assert!(matches!(
        reject(&state, owner(), &held.id, Some("too late")).await,
        Err(ServerError::Conflict(_))
    ));
    assert_eq!(fx.stub.calls().len(), 1);
    assert_eq!(show(&state, &held.id).await.execution.state, "executed");

    // Two concurrent approvals of a fresh proposal: one wins, the effect is once.
    let second = create(&state, refund_request(json!({ "amount_usd": 20 }))).await.unwrap();
    fx.note(format_args!("second: {second:?}"));
    let (a, b) = tokio::join!(
        approve(&state, owner(), &second.id, None),
        approve(&state, owner(), &second.id, None)
    );
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "{a:?} {b:?}"
    );
    assert_eq!(
        fx.stub.calls_of("stripe.refunds.create").len(),
        2,
        "one more effect, not two"
    );
    assert_eq!(fx.stub.effect_count(), 2);
}

/// The requesting agent reaches the API unauthenticated, exactly like the
/// owner's own tools, so being unauthenticated must not make a caller the
/// owner: deciding as the local owner needs the approver credential from the
/// sandbox-hidden connector proposal directory. Without it (none, a wrong one,
/// one for another directory) neither approve nor reject works, nothing runs, and the
/// proposal stays pending; with it the decision goes through.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_unauthenticated_caller_without_the_approver_credential_cannot_decide() {
    let fx = fixture(
        "an_unauthenticated_caller_without_the_approver_credential_cannot_decide",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(
        &state,
        refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("held");
    fx.note(format_args!("held: {held:?}"));

    let wrong = {
        let mut headers = HeaderMap::new();
        headers.insert(APPROVER_HEADER, "not-the-credential".parse().unwrap());
        headers
    };
    let other_state = tempfile::tempdir().unwrap();
    let foreign = {
        let dir = other_state.path().join("proposals");
        initialize_approver_credential(&dir).unwrap();
        let token = read_approver_token(&dir).unwrap().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(APPROVER_HEADER, token.parse().unwrap());
        headers
    };
    for headers in [HeaderMap::new(), wrong, foreign] {
        let approve = approve_proposal(
            Extension(tenant()),
            Extension(owner()),
            State(state.clone()),
            headers.clone(),
            Path(held.id.clone()),
            None,
        )
        .await;
        assert!(
            matches!(approve, Err(ServerError::Forbidden(_))),
            "{approve:?}"
        );
        let reject = reject_proposal(
            Extension(tenant()),
            Extension(owner()),
            State(state.clone()),
            headers,
            Path(held.id.clone()),
            Some(Json(DecideProposalRequest {
                note: Some("no".to_string()),
            })),
        )
        .await;
        assert!(
            matches!(reject, Err(ServerError::Forbidden(_))),
            "{reject:?}"
        );
    }
    assert_eq!(show(&state, &held.id).await.status, ProposalStatus::Pending);
    assert!(fx.stub.calls().is_empty(), "nothing ran");

    // The credential is the directory's own, owner-only on disk (a Unix mode).
    #[cfg(unix)]
    let proposal_dir = state.config.connector_proposals_dir.clone().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(proposal_dir.join("approver.token"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o077,
            0,
            "the credential is private to the owner: {mode:o}"
        );
    }

    // The owner's own tools present it.
    let done = approve(&state, owner(), &held.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(fx.stub.calls().len(), 1);
}

/// A restricted org: only the chain or a grant holder decides, approving over
/// the caller's spend envelope is refused and escalated (never approved), and
/// the right `DraftApproval` notices reach the router.
#[tokio::test]
#[serial_test::serial(env)]
async fn only_the_chain_may_approve_and_an_over_envelope_spend_escalates() {
    let fx = fixture(
        "only_the_chain_may_approve_and_an_over_envelope_spend_escalates",
        Some(ORG),
    );
    let state = state(&fx, &refund_action(&fx, false)).await;

    // $150 is within the finance lead's $200: routed to ana by account.
    let small = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("small: {small:?}"));
    assert_eq!(small.routing.chain, ["finance_lead", "founder"]);
    assert_eq!(small.routing.notify_level, Some(0));
    let notices = fx.router.all();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, NotificationKind::DraftApproval);
    assert_eq!(
        notices[0].recipient,
        NotificationRecipient::User("acct-ana".to_string())
    );
    assert_eq!(
        notices[0].correlation_id.as_deref(),
        Some(small.id.as_str())
    );
    assert_eq!(
        notices[0].payload.extras["approval_category"],
        "spend.approve"
    );
    assert_eq!(
        notices[0].payload.extras["escalation_chain"],
        json!(["finance_lead", "founder"])
    );

    // ian holds neither the grant nor a chain role; an unknown account decides nothing.
    for who in ["acct-ian", "acct-nobody"] {
        assert!(
            matches!(
                approve(&state, principal(who), &small.id, None).await,
                Err(ServerError::Forbidden(_))
            ),
            "{who}"
        );
        assert!(matches!(
            reject(&state, principal(who), &small.id, Some("no")).await,
            Err(ServerError::Forbidden(_))
        ));
    }
    assert!(
        fx.stub.calls().is_empty(),
        "no refused decision reached the connector"
    );
    assert_eq!(
        show(&state, &small.id).await.status,
        ProposalStatus::Pending
    );

    // ana approves her own level.
    let done = approve(&state, principal("acct-ana"), &small.id, None)
        .await
        .expect("ana approves");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    assert_eq!(
        done.decision.as_ref().unwrap().person.as_deref(),
        Some("ana")
    );
    assert_eq!(fx.stub.effect_count(), 1);

    // $5000 is routed past ana's envelope straight to the founder level...
    let before = fx.router.all().len();
    let large = create(&state, refund_request(json!({ "amount_usd": 5000 }))).await.unwrap();
    fx.note(format_args!("large: {large:?}"));
    assert_eq!(large.routing.notify_level, Some(1));
    let routed = fx.router.all();
    assert_eq!(
        routed[before].recipient,
        NotificationRecipient::User("acct-zed".to_string())
    );
    // ...and ana trying anyway is refused, escalated and recorded, not approved.
    let refusal = approve(&state, principal("acct-ana"), &large.id, None)
        .await
        .expect_err("over envelope");
    fx.note(format_args!("refusal: {refusal:?}"));
    assert!(
        matches!(&refusal, ServerError::Forbidden(message) if message.contains("exceeds") && message.contains("founder")),
        "{refusal:?}"
    );
    let after_refusal = show(&state, &large.id).await;
    assert_eq!(after_refusal.status, ProposalStatus::Pending);
    assert_eq!(after_refusal.escalations.len(), 1);
    assert_eq!(
        after_refusal.escalations[0].to_role.as_deref(),
        Some("founder")
    );
    assert_eq!(
        after_refusal.escalations[0].from_person.as_deref(),
        Some("ana")
    );
    let escalated: Vec<_> = fx
        .router
        .all()
        .into_iter()
        .filter(|n| n.payload.extras["escalated"] == true)
        .collect();
    assert_eq!(escalated.len(), 1);
    assert_eq!(
        escalated[0].recipient,
        NotificationRecipient::User("acct-zed".to_string())
    );
    assert!(artifact_text(&fx, &large).contains("## Escalation"));
    assert_eq!(
        fx.stub.effect_count(),
        1,
        "the over-envelope attempt ran nothing"
    );
    // A repeated attempt does not pile up escalation records.
    let repeated = approve(&state, principal("acct-ana"), &large.id, None).await;
    fx.note(format_args!("repeated: {repeated:?}"));
    assert_eq!(show(&state, &large.id).await.escalations.len(), 1);

    // The founder approves it.
    let done = approve(&state, principal("acct-zed"), &large.id, Some("approved"))
        .await
        .expect("zed approves");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    assert_eq!(fx.stub.effect_count(), 2);
    assert_eq!(fx.stub.calls()[1].arguments, json!({ "amount_usd": 5000 }));

    // publication.approve routes through its own chain.
    let post = create(
        &state,
        CreateProposalRequest {
            extension: "cms-publisher".to_string(),
            tool: "cms.publish_post".to_string(),
            arguments: json!({ "slug": "hello" }),
            session_id: SESSION.to_string(),
            supporting_documents: vec![],
        },
    )
    .await
    .unwrap();
    fx.note(format_args!("post: {post:?}"));
    assert_eq!(post.approval_category, "publication.approve");
    assert_eq!(post.routing.chain, ["marketing_lead", "founder"]);
    assert!(post.artifact_path.starts_with("departments/marketing/outbox/posts/"));
    // Marketing's lead may not approve a spend; the founder (wildcard) may decide anything.
    let refund = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("refund: {refund:?}"));
    assert!(matches!(
        approve(&state, principal("acct-mia"), &refund.id, None).await,
        Err(ServerError::Forbidden(_))
    ));
}

/// A rejection needs a reason, is authorized like an approval, records the
/// decision in the artifact, and the proposal never runs.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_rejected_proposal_never_runs() {
    let fx = fixture("a_rejected_proposal_never_runs", Some(ORG));
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));

    assert!(matches!(
        reject(&state, principal("acct-ana"), &held.id, None).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        reject(&state, principal("acct-ana"), &held.id, Some("   ")).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        reject(&state, principal("acct-ian"), &held.id, Some("not mine")).await,
        Err(ServerError::Forbidden(_))
    ));
    let rejected = reject(
        &state,
        principal("acct-ana"),
        &held.id,
        Some("duplicate of ch_0"),
    )
    .await
    .expect("rejected");
    fx.note(format_args!("rejected: {rejected:?}"));
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    assert_eq!(rejected.execution.state, "not_started");
    assert_eq!(
        rejected.decision.unwrap().note.as_deref(),
        Some("duplicate of ch_0")
    );
    let text = artifact_text(&fx, &held);
    assert!(
        text.contains("**rejected**") && text.contains("> duplicate of ch_0"),
        "{text}"
    );
    assert!(matches!(
        approve(&state, principal("acct-zed"), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));
    assert!(matches!(
        reject(&state, principal("acct-ana"), &held.id, Some("again")).await,
        Err(ServerError::Conflict(_))
    ));
    assert!(fx.stub.calls().is_empty());
}

/// The proposal store, not the workspace artifact, decides what runs: an agent that
/// rewrites its pending proposal's payload after the fact changes nothing.
#[tokio::test]
#[serial_test::serial(env)]
async fn editing_the_artifact_does_not_change_what_an_approval_runs() {
    let fx = fixture(
        "editing_the_artifact_does_not_change_what_an_approval_runs",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let path = fx.workspace.path().join(&held.artifact_path);
    let forged = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"amount_usd\": 10", "\"amount_usd\": 99999");
    std::fs::write(&path, forged).unwrap();

    let done = approve(&state, owner(), &held.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    assert_eq!(fx.stub.calls()[0].arguments, json!({ "amount_usd": 10 }));
    // The tampered file is not the proposal's artifact any longer only if its
    // marker was removed; here it still is, so the receipt is appended to it.
    assert!(std::fs::read_to_string(&path).unwrap().contains("## Execution receipt"));

    // An artifact replaced by something else is left alone; the effect still stands.
    let second = create(&state, refund_request(json!({ "amount_usd": 11 }))).await.unwrap();
    fx.note(format_args!("second: {second:?}"));
    let second_path = fx.workspace.path().join(&second.artifact_path);
    std::fs::write(&second_path, "# not the proposal\n").unwrap();
    let done = approve(&state, owner(), &second.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    assert_eq!(
        std::fs::read_to_string(&second_path).unwrap(),
        "# not the proposal\n"
    );
    assert_eq!(fx.stub.effect_count(), 2);
}

/// An approval with nothing to run it (no integration action registered for
/// the tool, and a connector that declares no stdio server the server could
/// start, M7e) is refused before anything is claimed, so it can be approved
/// once the operator registers an action.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_approval_with_nothing_registered_to_run_it_is_refused_unclaimed() {
    let fx = fixture(
        "an_approval_with_nothing_registered_to_run_it_is_refused_unclaimed",
        None,
    );
    // The installed connector without its stdio server: only its policy.
    let installed = fx._home.path().join("extensions/stripe-finance/extension.toml");
    let declared = "[[mcp_servers]]\nname = \"stripe\"\ntype = \"stdio\"\ncommand = \"ah-mcp-connector\"\nargs = [\"stripe\"]\n";
    let text = std::fs::read_to_string(&installed).unwrap();
    assert!(
        text.contains(declared),
        "the fixture's server block changed"
    );
    std::fs::write(&installed, text.replace(declared, "")).unwrap();
    let unregistered = file_backed_state(&fx, &[]).await;
    let held = create(&unregistered, refund_request(json!({ "amount_usd": 10 })))
        .await
        .unwrap();
    fx.note(format_args!("held: {held:?}"));
    let refusal = approve(&unregistered, owner(), &held.id, None)
        .await
        .expect_err("nothing registered");
    fx.note(format_args!("refusal: {refusal:?}"));
    assert!(
        matches!(&refusal, ServerError::UnprocessableEntity(m) if m.contains("stripe.refunds.create")),
        "{refusal:?}"
    );
    assert_eq!(
        show(&unregistered, &held.id).await.status,
        ProposalStatus::Pending
    );

    // The operator registers the action; the same proposal then runs, once.
    let registered = file_backed_state(&fx, &refund_action(&fx, false)).await;
    let done = approve(&registered, owner(), &held.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    assert_eq!(fx.stub.effect_count(), 1);
}

/// A connector that answers with a refusal is a failed effect: recorded with
/// its receipt, never retried, and a replay is refused.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_connector_refusal_is_a_failed_effect_and_is_not_retried() {
    let fx = fixture(
        "a_connector_refusal_is_a_failed_effect_and_is_not_retried",
        None,
    );
    let state = state(&fx, &refund_action(&fx, true)).await;
    fx.stub.answer_with_status(500);
    let held = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let done = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(done.execution.state, "failed");
    assert_eq!(done.execution.retryable, Some(false));
    let receipt = done.execution.receipt.unwrap();
    assert_eq!(
        (receipt.outcome.as_str(), receipt.status),
        ("execution_failed", Some(500))
    );
    assert_eq!(
        fx.stub.calls().len(),
        1,
        "an answered refusal is not re-sent"
    );
    assert!(matches!(
        approve(&state, owner(), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));
    assert_eq!(fx.stub.calls().len(), 1);
    assert!(artifact_text(&fx, &held).contains("`execution_failed`"));
}

/// A connector that cannot be reached never saw the call, so the proposal is
/// approved but retryable; approving again once it is reachable runs it once.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_send_that_never_connected_is_retried_by_approving_again() {
    let fx = fixture(
        "a_send_that_never_connected_is_retried_by_approving_again",
        None,
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "stripe.refunds.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), false),
    )];
    let broken = file_backed_state(&fx, &down).await;
    let held = create(&broken, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let first = approve(&broken, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("first: {first:?}"));
    assert_eq!(first.execution.state, "failed");
    assert_eq!(first.execution.retryable, Some(true));
    assert_eq!(
        first.execution.receipt.as_ref().unwrap().outcome,
        "dispatch_failed"
    );
    assert!(fx.stub.calls().is_empty());

    let healthy = file_backed_state(&fx, &refund_action(&fx, false)).await;
    let again = approve(&healthy, owner(), &held.id, None).await.expect("retried");
    fx.note(format_args!("again: {again:?}"));
    assert_eq!(again.execution.state, "executed");
    assert_eq!(again.execution.receipt.as_ref().unwrap().attempts, 2);
    assert_eq!(fx.stub.effect_count(), 1);
}

/// A lost answer: an idempotent receiver is re-sent under the same key (and
/// deduplicates, so the effect is still once); a receiver with no idempotency
/// or lookup leaves the outcome ambiguous, and approving again does **not**
/// send blindly.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_lost_answer_is_recovered_only_as_the_registration_allows() {
    // Idempotent registration: resent, deduplicated, one effect.
    let fx = fixture(
        "a_lost_answer_is_recovered_only_as_the_registration_allows",
        None,
    );
    let state_idempotent = state(&fx, &refund_action(&fx, true)).await;
    let held = create(
        &state_idempotent,
        refund_request(json!({ "amount_usd": 10 })),
    )
    .await
    .unwrap();
    fx.note(format_args!("held: {held:?}"));
    fx.stub.lose_next_answers(1);
    let done = approve(&state_idempotent, owner(), &held.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed", "{done:?}");
    assert_eq!(done.execution.receipt.as_ref().unwrap().attempts, 2);
    assert_eq!(fx.stub.calls().len(), 2, "sent twice under one key");
    assert!(
        fx.stub
            .calls()
            .iter()
            .all(|c| c.idempotency_key.as_deref() == Some(held.id.as_str()))
    );
    assert_eq!(
        fx.stub.effect_count(),
        1,
        "the receiver deduplicated: the effect happened once"
    );

    // Non-idempotent registration, no lookup: ambiguous, and never re-sent blind.
    let fx = fixture(
        "a_lost_answer_is_recovered_only_as_the_registration_allows",
        None,
    );
    let state_plain = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state_plain, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    fx.stub.lose_next_answers(1);
    let done = approve(&state_plain, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "ambiguous", "{done:?}");
    assert!(done.execution.reason.is_some());
    assert_eq!(fx.stub.calls().len(), 1);
    assert_eq!(fx.stub.effect_count(), 1);
    // Approving again (resuming) must not send: it could do the effect twice.
    let again = approve(&state_plain, owner(), &held.id, None).await.expect("resumed");
    fx.note(format_args!("again: {again:?}"));
    assert_eq!(again.execution.state, "ambiguous");
    assert_eq!(
        fx.stub.calls().len(),
        1,
        "no blind re-send of an ambiguous effect"
    );
    assert_eq!(fx.stub.effect_count(), 1);
}

/// The gateway endpoint holds only what the connector's policy says is
/// write-gated, from the server's own Extension store, and refuses the rest.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_gateway_endpoint_refuses_what_is_not_write_gated_and_validates_its_input() {
    let fx = fixture(
        "the_gateway_endpoint_refuses_what_is_not_write_gated_and_validates_its_input",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let try_create = |extension: &str, tool: &str, arguments: Value, session: &str| {
        let request = CreateProposalRequest {
            extension: extension.to_string(),
            tool: tool.to_string(),
            arguments,
            session_id: session.to_string(),
            supporting_documents: vec![],
        };
        let state = state.clone();
        async move { create(&state, request).await }
    };
    let ws = fx.workspace.path();
    // Read-only, forbidden and unclassified tools are not proposals.
    for tool in [
        "stripe.balance.get",
        "stripe.payouts.create",
        "stripe.unknown",
    ] {
        let err = try_create("stripe-finance", tool, json!({}), SESSION).await.expect_err(tool);
        assert!(
            matches!(err, ServerError::UnprocessableEntity(_)),
            "{tool}: {err:?}"
        );
    }
    // A missing or malformed amount is refused.
    for arguments in [
        json!({}),
        json!({ "amount_usd": "150" }),
        json!({ "amount_usd": -1 }),
    ] {
        let err = try_create(
            "stripe-finance",
            "stripe.refunds.create",
            arguments,
            SESSION,
        )
        .await
        .expect_err("amount");
        assert!(matches!(err, ServerError::BadRequest(_)), "{err:?}");
    }
    // Unknown connector, a name that is not a slug, no session.
    assert!(matches!(
        try_create("no-such-connector", "x.y", json!({}), SESSION).await,
        Err(ServerError::NotFound(_))
    ));
    assert!(matches!(
        try_create("../stripe-finance", "x.y", json!({}), SESSION).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        try_create(
            "stripe-finance",
            "stripe.refunds.create",
            json!({ "amount_usd": 1 }),
            " "
        )
        .await,
        Err(ServerError::BadRequest(_))
    ));
    // Nothing was written or recorded by any of them.
    assert!(!ws.join("departments").exists());
    let listed = list_proposals(
        Extension(tenant()),
        State(state.clone()),
        Query(ProposalListQuery::default()),
    )
    .await
    .unwrap()
    .0;
    assert!(listed.proposals.is_empty());
    assert!(fx.stub.calls().is_empty());
}

/// Listing filters by department and status; ids are validated; a multi-tenant
/// server refuses the whole surface.
#[tokio::test]
#[serial_test::serial(env)]
async fn proposals_list_filter_validate_and_are_refused_when_multi_tenant() {
    let fx = fixture(
        "proposals_list_filter_validate_and_are_refused_when_multi_tenant",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let refund = create(&state, refund_request(json!({ "amount_usd": 5 }))).await.unwrap();
    fx.note(format_args!("refund: {refund:?}"));
    let post = create(
        &state,
        CreateProposalRequest {
            extension: "cms-publisher".to_string(),
            tool: "cms.publish_post".to_string(),
            arguments: json!({}),
            session_id: SESSION.to_string(),
            supporting_documents: vec![],
        },
    )
    .await
    .unwrap();
    fx.note(format_args!("post: {post:?}"));
    approve(&state, owner(), &refund.id, None).await.unwrap();

    let list = |department: Option<&str>, status: Option<&str>| {
        let state = state.clone();
        let query = ProposalListQuery {
            department: department.map(str::to_string),
            status: status.map(str::to_string),
        };
        async move { list_proposals(Extension(tenant()), State(state), Query(query)).await }
    };
    let ids = |response: Result<Json<ah_rest_api_contract::ProposalListResponse>, ServerError>| -> Vec<String> {
        response.expect("list").0.proposals.into_iter().map(|p| p.id).collect()
    };
    assert_eq!(
        ids(list(None, None).await),
        [refund.id.clone(), post.id.clone()],
        "oldest first"
    );
    assert_eq!(
        ids(list(Some("finance"), None).await),
        vec![refund.id.clone()]
    );
    assert_eq!(
        ids(list(None, Some("pending")).await),
        vec![post.id.clone()]
    );
    assert_eq!(
        ids(list(None, Some("approved")).await),
        vec![refund.id.clone()]
    );
    assert!(ids(list(Some("legal"), None).await).is_empty());
    assert!(matches!(
        list(None, Some("done")).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        get_proposal(
            Extension(tenant()),
            State(state.clone()),
            Path("../../etc/passwd".to_string())
        )
        .await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        get_proposal(
            Extension(tenant()),
            State(state.clone()),
            Path("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B".to_string())
        )
        .await,
        Err(ServerError::NotFound(_))
    ));

    let mut multi = state.clone();
    multi.config.deployment_mode = ah_rest_server::config::DeploymentMode::MultiTenant;
    assert!(matches!(
        list_proposals(
            Extension(tenant()),
            State(multi.clone()),
            Query(ProposalListQuery::default())
        )
        .await,
        Err(ServerError::NotFound(_))
    ));
    assert!(matches!(
        create(&multi, refund_request(json!({ "amount_usd": 1 }))).await,
        Err(ServerError::NotFound(_))
    ));
}

/// The first proposal on a fresh state directory gives an unauthenticated
/// caller no credential. The connector proposal directory and its approver
/// credential exist before
/// any request (the server created them when it was built); holding the first
/// proposal and deciding it with a missing or bogus credential neither creates,
/// replaces nor reveals one, and decides nothing. A directory its owner never
/// initialized is not created by a request either, so the requesting agent can
/// never be the one that creates the credential (which a sandbox started
/// before it existed would not hide).
#[tokio::test]
#[serial_test::serial(env)]
async fn the_first_proposal_on_a_fresh_state_directory_gives_an_unauthenticated_caller_no_credential()
 {
    let fx = fixture(
        "the_first_proposal_on_a_fresh_state_directory_gives_an_unauthenticated_caller_no_credential",
        None,
    );
    let proposal_dir = fx.state_dir.path().join("proposals");
    assert!(!proposal_dir.exists(), "a fresh state directory");
    let state = state(&fx, &refund_action(&fx, false)).await;
    let token_path = proposal_dir.join("approver.token");
    let token = std::fs::read_to_string(&token_path).expect("created when the server was built");
    assert_eq!(token.trim().len(), 64);

    let held = create(
        &state,
        refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("the first proposal");
    fx.note(format_args!("held: {held:?}"));
    let wire = serde_json::to_string(&held).unwrap();
    assert!(
        !wire.contains(token.trim()),
        "the proposal carries no credential"
    );
    assert!(!artifact_text(&fx, &held).contains(token.trim()));

    let bogus = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(APPROVER_HEADER, value.parse().unwrap());
        headers
    };
    for headers in [
        HeaderMap::new(),
        bogus("x"),
        bogus(&"0".repeat(64)),
        bogus(&token.trim()[..63]),
    ] {
        let decided = approve_proposal(
            Extension(tenant()),
            Extension(owner()),
            State(state.clone()),
            headers,
            Path(held.id.clone()),
            None,
        )
        .await;
        assert!(
            matches!(decided, Err(ServerError::Forbidden(_))),
            "{decided:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&token_path).unwrap(),
        token,
        "no request replaced the credential"
    );
    assert_eq!(show(&state, &held.id).await.status, ProposalStatus::Pending);
    assert!(fx.stub.calls().is_empty(), "nothing ran");

    // A directory nobody initialized: requests fail closed and create nothing.
    std::fs::remove_dir_all(&proposal_dir).unwrap();
    let refused = create(&state, refund_request(json!({ "amount_usd": 5 }))).await;
    fx.note(format_args!("refused: {refused:?}"));
    assert!(refused.is_err(), "{refused:?}");
    let decided = approve_proposal(
        Extension(tenant()),
        Extension(owner()),
        State(state.clone()),
        bogus("x"),
        Path(held.id.clone()),
        None,
    )
    .await;
    assert!(decided.is_err(), "{decided:?}");
    assert!(!proposal_dir.exists(), "no request created the directory");
    assert!(fx.stub.calls().is_empty());
}

/// The agent replaces its proposal's artifact before the approval: with a
/// FIFO (an append that opened or read it blocking would hang the approval)
/// and with a symlink to a file elsewhere that carries the proposal's marker.
/// Either way the approval returns, the effect runs once and is recorded in
/// the proposal store, and nothing is written through the replacement.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_replaced_artifact_neither_blocks_nor_redirects_an_approval_and_the_effect_is_recorded() {
    let fx = fixture(
        "a_replaced_artifact_neither_blocks_nor_redirects_an_approval_and_the_effect_is_recorded",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;

    let held = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let path = fx.workspace.path().join(&held.artifact_path);
    std::fs::remove_file(&path).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&path).status().expect("mkfifo runs");
    assert!(made.success());
    let done = tokio::time::timeout(
        Duration::from_secs(60),
        approve(&state, owner(), &held.id, None),
    )
    .await
    .expect("the approval did not block on the FIFO")
    .expect("approved");
    assert_eq!(done.execution.state, "executed", "{:?}", done.execution);
    assert_eq!(show(&state, &held.id).await.execution.state, "executed");
    assert_eq!(fx.stub.calls().len(), 1);

    let second = create(&state, refund_request(json!({ "amount_usd": 20 }))).await.unwrap();
    fx.note(format_args!("second: {second:?}"));
    let path = fx.workspace.path().join(&second.artifact_path);
    let original = std::fs::read_to_string(&path).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("copied.md");
    std::fs::write(&target, &original).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let done = approve(&state, owner(), &second.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed", "{:?}", done.execution);
    assert_eq!(fx.stub.calls().len(), 2);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        original,
        "nothing was appended through the symlink"
    );
}

/// A `502`, `503` or `504` from the effect target does not show whether the
/// call reached the connector behind it: it is recovered like a lost answer,
/// never recorded as a definite failure. Without an idempotent receiver or a
/// lookup the effect stays `ambiguous` and is not re-sent, even when approved
/// again; an idempotent receiver is re-sent under the same key, within the
/// bound.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_gateway_error_from_the_effect_target_is_ambiguous_and_never_resent_blindly() {
    let fx = fixture(
        "a_gateway_error_from_the_effect_target_is_ambiguous_and_never_resent_blindly",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    fx.stub.answer_with_status(502);
    let held = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let done = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(done.execution.state, "ambiguous", "{:?}", done.execution);
    assert!(
        done.execution.reason.as_deref().is_some_and(|reason| reason.contains("502")),
        "{:?}",
        done.execution
    );
    assert_eq!(fx.stub.calls().len(), 1);
    let again = approve(&state, owner(), &held.id, None).await.expect("resumed");
    fx.note(format_args!("again: {again:?}"));
    assert_eq!(again.execution.state, "ambiguous");
    assert_eq!(
        fx.stub.calls().len(),
        1,
        "an ambiguous effect is not re-sent"
    );

    let fx = fixture(
        "a_gateway_error_from_the_effect_target_is_ambiguous_and_never_resent_blindly",
        None,
    );
    let state = crate::state(&fx, &refund_action(&fx, true)).await;
    fx.stub.answer_with_status(503);
    let held = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let done = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "ambiguous", "{:?}", done.execution);
    let calls = fx.stub.calls();
    assert_eq!(
        calls.len(),
        3,
        "re-sent to an idempotent receiver, within the bound"
    );
    assert!(
        calls
            .iter()
            .all(|call| call.idempotency_key.as_deref() == Some(held.id.as_str())),
        "every send carried the same key: {calls:?}"
    );
}

/// A workspace whose organization configuration does not resolve refuses the
/// proposal (fail closed), and the refusal does not echo the configuration's
/// error to the caller, which is the requesting agent: the reason is logged.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_unresolvable_org_context_is_refused_without_echoing_its_error() {
    const DANGLING: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "secret-role-name-xyz"
grants = ["spend.approve"]

[[people]]
id = "ana"
roles = ["secret-role-name-xyz"]
"#;
    let fx = fixture(
        "an_unresolvable_org_context_is_refused_without_echoing_its_error",
        None,
    );
    // Valid when migrated; then the role definition is renamed, so the person
    // refers to a role the configuration no longer defines.
    let config = ah_org_context::migrate_org_toml_to_config(DANGLING)
        .expect("org migrates")
        .replace("id = \"secret-role-name-xyz\"", "id = \"renamed-role\"");
    assert!(config.contains("secret-role-name-xyz"), "{config}");
    let dir = fx.workspace.path().join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config).unwrap();
    let state = state(&fx, &refund_action(&fx, false)).await;
    let refused = create(&state, refund_request(json!({ "amount_usd": 10 })))
        .await
        .expect_err("an unresolvable org refuses");
    fx.note(format_args!("refused: {refused:?}"));
    let ServerError::UnprocessableEntity(message) = &refused else {
        panic!("{refused:?}");
    };
    assert!(
        !message.contains("secret-role-name-xyz"),
        "the configuration's error reached the caller: {message}"
    );
    assert!(message.contains("could not be resolved"), "{message}");
    assert!(fx.stub.calls().is_empty());
}

/// Operator decision B: `POST /api/v1/proposals` holds a call only for a live
/// session this server knows, in the workspace the server recorded for that
/// session. A caller-supplied `workspace_path` (an old field, or any extra
/// field) is ignored: the artifact lands in the session's workspace, and the
/// session's org configuration routes it. A blank id is `400`; an unknown or
/// ended session `403`; a session that recorded no workspace (or the
/// projection's `/tmp/workspace` placeholder) `422`. None of the refusals
/// writes anything or names a path.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_proposal_is_bound_to_a_known_live_session_and_its_recorded_workspace() {
    let fx = fixture(
        "a_proposal_is_bound_to_a_known_live_session_and_its_recorded_workspace",
        Some(ORG),
    );
    let state = state(&fx, &refund_action(&fx, false)).await;

    // A caller naming another directory as the workspace: ignored.
    let elsewhere = tempfile::tempdir().unwrap();
    let request: CreateProposalRequest = serde_json::from_value(json!({
        "extension": "stripe-finance",
        "tool": "stripe.refunds.create",
        "arguments": { "amount_usd": 150 },
        "session_id": SESSION,
        "workspace_path": elsewhere.path(),
    }))
    .expect("an unknown field is accepted and ignored");
    let held = create(&state, request).await.expect("held for the session");
    fx.note(format_args!("held: {held:?}"));
    assert_eq!(held.session_id.as_deref(), Some(SESSION));
    assert!(
        fx.workspace.path().join(&held.artifact_path).is_file(),
        "the artifact is in the session's workspace"
    );
    assert_eq!(
        std::fs::read_dir(elsewhere.path()).unwrap().count(),
        0,
        "nothing was written where the caller pointed"
    );
    // The session workspace's org routed it (ORG has a finance chain).
    assert!(!held.routing.chain.is_empty(), "{:?}", held.routing);

    let attempt = |session: &str| {
        let mut request = refund_request(json!({ "amount_usd": 5 }));
        request.session_id = session.to_string();
        let state = state.clone();
        async move { create(&state, request).await }
    };
    for blank in ["", "   "] {
        assert!(
            matches!(attempt(blank).await, Err(ServerError::BadRequest(_))),
            "{blank:?}"
        );
    }
    let unknown = attempt("no-such-session").await;
    let Err(ServerError::Forbidden(message)) = &unknown else {
        panic!("{unknown:?}");
    };
    assert!(message.contains("no-such-session"), "{message}");

    register_session(&state, "ended", "completed", Some(fx.workspace.path())).await;
    assert!(matches!(
        attempt("ended").await,
        Err(ServerError::Forbidden(_))
    ));
    register_session(&state, "no-workspace", "running", None).await;
    let missing = attempt("no-workspace").await;
    let Err(ServerError::UnprocessableEntity(message)) = &missing else {
        panic!("{missing:?}");
    };
    assert!(!message.contains('/'), "no path in the answer: {message}");
    let gone = tempfile::tempdir().unwrap();
    let gone_path = gone.path().to_path_buf();
    drop(gone);
    register_session(&state, "gone-workspace", "running", Some(&gone_path)).await;
    assert!(matches!(
        attempt("gone-workspace").await,
        Err(ServerError::UnprocessableEntity(_))
    ));

    // Only the first proposal was recorded.
    let listed = list_proposals(
        Extension(tenant()),
        State(state.clone()),
        Query(ProposalListQuery::default()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(listed.proposals.len(), 1);
    assert!(fx.stub.calls().is_empty());
}

/// A proposal the server cannot record is not held: the caller gets an error,
/// and the artifact the hold wrote is removed, so the workspace shows no
/// proposal that does not exist. (The table is dropped to make the database
/// refuse the record.)
#[tokio::test]
#[serial_test::serial(env)]
async fn a_proposal_that_cannot_be_recorded_leaves_no_artifact() {
    let fx = fixture(
        "a_proposal_that_cannot_be_recorded_leaves_no_artifact",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    sqlx::raw_sql("DROP TABLE connector_proposal_effects; DROP TABLE connector_proposals")
        .execute(state.db.pool())
        .await
        .expect("drop the proposal tables");
    let refused = create(&state, refund_request(json!({ "amount_usd": 5 }))).await;
    fx.note(format_args!("refused: {refused:?}"));
    assert!(
        matches!(refused, Err(ServerError::Internal(_))),
        "{refused:?}"
    );
    // The hold wrote into the outbox (the directory stays), and its artifact
    // is gone.
    let outbox = fx.workspace.path().join("departments/finance/outbox/refunds");
    assert!(outbox.is_dir(), "the hold wrote its artifact here");
    let leftovers: Vec<_> = std::fs::read_dir(&outbox)
        .expect("the outbox")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(fx.router.all().is_empty(), "nobody was told about it");
    assert!(fx.stub.calls().is_empty());
}

/// Restart and recovery from the database. A server approved two proposals
/// and stopped after their claims were recorded but before it recorded any
/// outcome (an hour ago, so the claims' leases have lapsed). A server started
/// over the same database reads the claims back, and approving again recovers
/// each effect only as the registration allows: a non-idempotent receiver
/// with no lookup is never sent the call again (the earlier claim may have
/// reached it), so that effect is recorded `ambiguous`, and the stopped
/// executor's late outcome is refused and kept, superseded, in the effect log;
/// a receiver registered as idempotent is sent the call once, under the
/// proposal id.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_claim_left_by_a_stopped_server_is_recovered_from_the_database_after_a_restart() {
    use ah_extensions::proposal::{
        Approver, DecisionError, EXECUTION_CLAIM_LEASE_SECONDS, ExecutionClaimError,
        ExecutionReceipt, ExecutionState, Verdict,
    };
    use ah_rest_server::proposal_store::ProposalStore;

    let fx = fixture(
        "a_claim_left_by_a_stopped_server_is_recovered_from_the_database_after_a_restart",
        None,
    );
    let database = fx.state_dir.path().join("server.sqlite");
    let database = database.to_str().expect("a UTF-8 path").to_string();
    let first = server_over(&fx, &refund_action(&fx, false), &database).await;
    register_session(&first, SESSION, "running", Some(fx.workspace.path())).await;
    let an_hour_ago = chrono::Utc::now() - chrono::Duration::hours(1);
    let mut stopped = Vec::new();
    for amount in [40, 60] {
        let held = create(&first, refund_request(json!({ "amount_usd": amount }))).await.unwrap();
        fx.note(format_args!("held: {held:?}"));
        let claim = ProposalStore::new(&first.db, ah_local_db::DEFAULT_TENANT_ID)
            .update(&held.id, |record| {
                record.decide(
                    &Approver {
                        subject: "owner".to_string(),
                        person: None,
                    },
                    Verdict::Approve,
                    None,
                    an_hour_ago,
                    EXECUTION_CLAIM_LEASE_SECONDS,
                )?;
                Ok::<_, DecisionError>(record.execution_claim().expect("claimed").to_string())
            })
            .await
            .expect("store")
            .expect("decided");
        stopped.push((held.id, claim));
    }
    drop(first);
    let [(unsafe_id, unsafe_claim), (idempotent_id, _)] = <[_; 2]>::try_from(stopped).unwrap();

    // Restarted with the receiver registered as not idempotent.
    let restarted = server_over(&fx, &refund_action(&fx, false), &database).await;
    for id in [&unsafe_id, &idempotent_id] {
        let shown = show(&restarted, id).await;
        assert_eq!(shown.status, ProposalStatus::Approved);
        assert_eq!(
            shown.execution.state, "executing",
            "the claim was read back"
        );
    }
    let resumed = approve(&restarted, owner(), &unsafe_id, None).await.expect("resumed");
    fx.note(format_args!("resumed: {resumed:?}"));
    assert_eq!(resumed.execution.state, "ambiguous");
    assert!(
        fx.stub.calls().is_empty(),
        "an effect that may have been sent is not sent blindly again"
    );

    // The stopped executor's outcome arrives late.
    let store = ProposalStore::new(&restarted.db, ah_local_db::DEFAULT_TENANT_ID);
    let late = store
        .record_execution(
            &unsafe_id,
            &unsafe_claim,
            ExecutionState::Executed {
                receipt: ExecutionReceipt {
                    outcome: "effect_performed".to_string(),
                    idempotency_key: unsafe_id.clone(),
                    status: Some(200),
                    response: json!({ "late": true }),
                    at: "2026-11-12T10:00:00Z".to_string(),
                    attempts: 1,
                },
            },
        )
        .await
        .expect("store");
    assert!(
        matches!(late, Err(ExecutionClaimError::StaleClaim(_))),
        "{late:?}"
    );
    assert_eq!(
        show(&restarted, &unsafe_id).await.execution.state,
        "ambiguous"
    );
    let effects = store.effects(&unsafe_id).await.expect("effects");
    assert_eq!(effects.len(), 2, "{effects:#?}");
    assert_eq!(effects[0].claim_token, unsafe_claim);
    assert!(
        effects[0].superseded,
        "the stopped executor's outcome is kept apart"
    );
    assert_eq!(
        effects[0].outcome.as_ref().map(|outcome| outcome.outcome.as_str()),
        Some("executed")
    );
    assert_eq!(
        effects[1].outcome.as_ref().map(|outcome| outcome.outcome.as_str()),
        Some("ambiguous")
    );
    assert!(!effects[1].superseded);

    // Restarted with the receiver registered as idempotent.
    let idempotent = server_over(&fx, &refund_action(&fx, true), &database).await;
    let done = approve(&idempotent, owner(), &idempotent_id, None).await.expect("sent");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "executed");
    let calls = fx.stub.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].idempotency_key.as_deref(),
        Some(idempotent_id.as_str())
    );
    let effects = ProposalStore::new(&idempotent.db, ah_local_db::DEFAULT_TENANT_ID)
        .effects(&idempotent_id)
        .await
        .expect("effects");
    assert_eq!(
        effects.len(),
        2,
        "the stopped claim and the one that sent: {effects:#?}"
    );
    assert_eq!(
        effects[0].outcome, None,
        "the stopped executor never answered"
    );
    assert_eq!(
        effects[1].outcome.as_ref().map(|outcome| outcome.outcome.as_str()),
        Some("executed")
    );
}

// ---------------------------------------------------------------------------
// The server's own capability check (`specs/Department-SaaS-Connectors.md`
// § "Capabilities and Grant Bundles for Connector Tool Calls", "What each
// effect does to a connector call": a `write_gated` call whose effect is
// `denied` is refused with `403` `capability-denied`, and no proposal is held)
// ---------------------------------------------------------------------------

/// A Google Docs-like connector whose suggestion tool escalates to
/// `docs.suggest.legal` on a folder the operator listed (decision O), and
/// whose reply tool has no condition.
const DOCS_SUGGEST_TOML: &str = r#"
name = "docs-suggest"
version = "1.0.0"
description = "Document suggestions connector."
categories = ["saas-connector"]

[[options]]
key = "legal_folder_ids"
type = "json"
schema = { type = "array", items = { type = "string" } }

[connector_policy]
department = "legal"
allowed_egress_hosts = ["docs.googleapis.com"]
write_gated_tools = [
  { tool = "gdocs.suggestions.create", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions", escalate = [
    { field = "$.folder_id", in_option = "legal_folder_ids", capability = "docs.suggest.legal" },
  ] },
  { tool = "gdocs.comments.reply", capability = "docs.suggest", artifact_dir = "departments/legal/outbox/suggestions" },
]
"#;

/// The capability of a call is the tool capability of its tool under the
/// top-level capability its rule names (`specs/Department-SaaS-Connectors.md`
/// § "Capability sets", "Each operation's capability"), which a refusal
/// names: these are the ones the tests' calls carry.
const REFUND_CAP: &str = "payments.refund.stripe_finance.stripe_refunds_create";
const PUBLISH_CAP: &str = "cms.publish.public.cms_publisher.cms_publish_post";
const SUGGEST_CAP: &str = "docs.suggest.docs_suggest.gdocs_suggestions_create";
const LEGAL_SUGGEST_CAP: &str = "docs.suggest.legal.docs_suggest.gdocs_suggestions_create";

/// Install one more connector Extension in the fixture's home. Called before
/// the server is built, so the server's capability registry, built at start
/// from its Extension store, holds its operations.
fn install(fx: &Fixture, name: &str, manifest: &str) {
    let dir = fx._home.path().join("extensions").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.toml"), manifest).unwrap();
}

/// Record the tenant-default workspace policy at `revision`, with the admin
/// `effects` over `standard`, in the server's own database: the record a
/// `PUT /api/v1/capability-policy/workspace` leaves, which the session's
/// steps read (the fixture's session runs for no catalog workspace).
///
/// It is written through the store, not the route: the route needs the
/// person's credential, `org.change` and the APR-AREQ6 confirmation, which
/// are the policy routes' claims (`approval_requests.rs`), not this route's.
/// What is read back is the real record, by the server's own resolution.
async fn seed_policy(state: &AppState, revision: u64, effects: Value) {
    seed_record(
        state,
        PolicyScope::Workspace,
        revision,
        CapabilityPolicyBody {
            effects: serde_json::from_value(effects).expect("policy entries"),
            ..Default::default()
        },
    )
    .await;
}

/// Record the organization policy with the cap `cap` (APR-AREQ9), as
/// [`seed_policy`] records a workspace policy.
async fn seed_org_cap(state: &AppState, cap: Value) {
    seed_record(
        state,
        PolicyScope::Org,
        1,
        CapabilityPolicyBody {
            cap: serde_json::from_value(cap).expect("cap entries"),
            ..Default::default()
        },
    )
    .await;
}

async fn seed_record(
    state: &AppState,
    scope: PolicyScope,
    revision: u64,
    policy: CapabilityPolicyBody,
) {
    let document = CapabilityPolicyDocument {
        scope,
        workspace: None,
        revision,
        policy,
        uses: Default::default(),
        audit: Vec::new(),
        // As a policy route creates it today: after the upgrade fill, which
        // therefore never touches it (`upgrade_admitted_at_start`).
        admitted_upgraded: true,
    };
    ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant())
        .create_approval(&ah_local_db::CreateApprovalRequestParams {
            kind: ah_local_db::RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some("operator".to_string()),
            approval: serde_json::to_value(&document).expect("a policy document"),
            expires_at: None,
        })
        .await
        .expect("the policy record");
}

/// `POST /api/v1/proposals` with `request`, answered in full.
async fn hold(
    state: &AppState,
    request: CreateProposalRequest,
) -> Result<CreateProposalResponse, ServerError> {
    Box::pin(create_proposal(
        Extension(tenant()),
        State(state.clone()),
        Json(request),
    ))
    .await
    .map(|(status, Json(answer))| {
        assert_eq!(status, axum::http::StatusCode::CREATED);
        answer
    })
}

async fn listed(state: &AppState) -> Vec<Proposal> {
    list_proposals(
        Extension(tenant()),
        State(state.clone()),
        Query(ProposalListQuery::default()),
    )
    .await
    .expect("list")
    .0
    .proposals
}

/// Assert `refused` is the `403` `capability-denied` problem naming
/// `capability`, `key` and the policy `revision`, as members a client reads
/// without parsing the detail.
fn assert_denied(refused: &ServerError, capability: &str, key: &str, revision: u64) {
    let problem = refused.to_problem();
    assert_eq!(problem.status, Some(403), "{problem:?}");
    assert!(
        problem.problem_type.ends_with("/capability-denied"),
        "{problem:?}"
    );
    assert_eq!(
        problem.errors.get("capability").map(Vec::as_slice),
        Some([capability.to_string()].as_slice()),
        "{problem:?}"
    );
    assert_eq!(
        problem.errors.get("key").map(Vec::as_slice),
        Some([key.to_string()].as_slice()),
        "{problem:?}"
    );
    assert_eq!(
        ah_rest_api_contract::problem_policy_revision(&problem),
        Some(revision),
        "{problem:?}"
    );
    assert!(
        problem.detail.contains(capability) && problem.detail.contains(key),
        "{problem:?}"
    );
    // The members survive the wire: what a client deserializes is the same.
    let wire: ah_rest_api_contract::ProblemDetails =
        serde_json::from_value(serde_json::to_value(&problem).unwrap()).unwrap();
    assert_eq!(
        ah_rest_api_contract::problem_policy_revision(&wire),
        Some(revision)
    );
}

/// A policy that denies the refund's capability, by any kind of key that
/// covers it, refuses the call with `403` `capability-denied` naming the
/// capability, the key and the revision. Nothing is held: no proposal, no
/// artifact, no notice, and the connector is never called.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_write_the_policy_denies_is_refused_with_403_and_nothing_is_held() {
    let fx = fixture(
        "a_write_the_policy_denies_is_refused_with_403_and_nothing_is_held",
        Some(ORG),
    );
    for key in [
        "payments.refund",
        "family:payments",
        "class:spend",
        "bundle:spend.approve",
        "tier:write_gated",
    ] {
        let state = state(&fx, &[]).await;
        seed_policy(&state, 5, json!({ key: { "effect": "denied" } })).await;
        let refused = hold(
            &state,
            refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
        )
        .await
        .expect_err("a denied write is refused");
        fx.note(format_args!("{key}: {refused:?}"));
        assert_denied(&refused, REFUND_CAP, key, 5);
        assert!(listed(&state).await.is_empty(), "{key}: nothing is held");
    }
    assert!(
        !fx.workspace.path().join("departments").exists(),
        "no artifact was written"
    );
    assert!(fx.router.all().is_empty(), "nobody was told");
    assert!(fx.stub.calls().is_empty(), "the connector was never called");
}

/// Any effect but `denied` holds the call for a person exactly as before:
/// `approval`, and `unattended` too, because policy settlement of a write is
/// not built. Another capability's denial does not touch it. Every answer
/// carries the policy revision (APR-AREQ11), the `201` and the `403` alike,
/// and `0` when no policy was ever written.
#[tokio::test]
#[serial_test::serial(env)]
async fn any_other_effect_holds_the_call_as_before_and_every_answer_carries_the_revision() {
    let fx = fixture(
        "any_other_effect_holds_the_call_as_before_and_every_answer_carries_the_revision",
        Some(ORG),
    );
    // No policy at all: `standard`, revision 0.
    let state_0 = state(&fx, &[]).await;
    let held = hold(
        &state_0,
        refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("held under standard");
    assert_eq!(held.status, "proposal_queued");
    assert_eq!(held.policy_revision, Some(0));

    for (effect, revision) in [("approval", 7), ("unattended", 8)] {
        let state = state(&fx, &[]).await;
        seed_policy(
            &state,
            revision,
            json!({
                "payments.refund": { "effect": effect },
                "cms.publish.public": { "effect": "denied" },
            }),
        )
        .await;
        let held = hold(
            &state,
            refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
        )
        .await
        .unwrap_or_else(|err| panic!("{effect}: held, got {err:?}"));
        fx.note(format_args!("{effect}: {held:?}"));
        assert_eq!(held.status, "proposal_queued", "{effect}");
        assert_eq!(held.approval_category, "spend.approve", "{effect}");
        assert_eq!(held.proposal.status, ProposalStatus::Pending, "{effect}");
        assert!(held.proposal.decision.is_none(), "{effect}: nobody decided");
        assert_eq!(held.policy_revision, Some(revision), "{effect}");
        assert_eq!(held.proposal.policy_revision, Some(revision), "{effect}");
        assert_eq!(
            show(&state, &held.proposal_id).await.policy_revision,
            Some(revision)
        );
        // The denied publication, in the same workspace, is refused.
        let refused = hold(
            &state,
            CreateProposalRequest {
                extension: "cms-publisher".to_string(),
                tool: "cms.publish_post".to_string(),
                arguments: json!({ "title": "Launch" }),
                session_id: SESSION.to_string(),
                supporting_documents: Vec::new(),
            },
        )
        .await
        .expect_err("the denied capability is refused");
        assert_denied(&refused, PUBLISH_CAP, "cms.publish.public", revision);
        assert_eq!(listed(&state).await.len(), 1, "{effect}");
    }
    assert!(fx.stub.calls().is_empty(), "a held call never runs");
}

/// Without trusted option values the server cannot tell whether an
/// `escalate` condition matches, so it judges the call under the strictest
/// effect of the rule's own capability and every condition's. That is what
/// keeps it closed where the refinement is looser than the rule's capability:
/// an admin entry on the refinement itself (APR-AREQ7: a refinement inherits
/// only "when R has no entry of its own"), and an organization cap, which
/// matches a capability by its exact name. Each of these is refused with
/// `403`, naming the capability and the key that denied it; nothing is held.
#[tokio::test]
#[serial_test::serial(env)]
async fn without_trusted_options_a_call_takes_the_strictest_of_its_candidate_capabilities() {
    let fx = fixture(
        "without_trusted_options_a_call_takes_the_strictest_of_its_candidate_capabilities",
        Some(ORG),
    );
    install(&fx, "docs-suggest", DOCS_SUGGEST_TOML);
    let suggestion = || CreateProposalRequest {
        extension: "docs-suggest".to_string(),
        tool: "gdocs.suggestions.create".to_string(),
        arguments: json!({ "document_id": "doc-1", "folder_id": "marketing", "text": "s" }),
        session_id: SESSION.to_string(),
        supporting_documents: Vec::new(),
    };

    // Finding 1: the refinement's own entry is looser than the rule's.
    let state_entries = state(&fx, &[]).await;
    seed_policy(
        &state_entries,
        3,
        json!({
            "docs.suggest": { "effect": "denied" },
            "docs.suggest.legal": { "effect": "approval" },
        }),
    )
    .await;
    let refused = hold(&state_entries, suggestion())
        .await
        .expect_err("the rule's own capability is denied");
    fx.note(format_args!("refinement entry: {refused:?}"));
    assert_denied(&refused, SUGGEST_CAP, "docs.suggest", 3);
    assert!(listed(&state_entries).await.is_empty());

    // Finding 2: an organization cap on the rule's capability, no workspace
    // entry; the cap does not reach the refinement by name.
    let state_cap = state(&fx, &[]).await;
    seed_org_cap(
        &state_cap,
        json!({ "docs.suggest": { "effect": "denied" } }),
    )
    .await;
    let refused = hold(&state_cap, suggestion())
        .await
        .expect_err("the capped capability is denied");
    fx.note(format_args!("org cap: {refused:?}"));
    assert_denied(&refused, SUGGEST_CAP, "docs.suggest", 0);
    assert!(listed(&state_cap).await.is_empty());

    // The refinement denied, the rule's own capability at approval: still
    // refused, naming the refinement.
    let state_legal = state(&fx, &[]).await;
    seed_policy(
        &state_legal,
        4,
        json!({
            "docs.suggest": { "effect": "approval" },
            "docs.suggest.legal": { "effect": "denied" },
        }),
    )
    .await;
    let refused = hold(&state_legal, suggestion()).await.expect_err("the refinement is denied");
    assert_denied(&refused, LEGAL_SUGGEST_CAP, "docs.suggest.legal", 4);
    assert!(listed(&state_legal).await.is_empty());
    assert!(fx.stub.calls().is_empty());
}

/// The server, not the gateway, judges a call's `escalate` capabilities
/// (decision O): a suggestion whose condition can select
/// `docs.suggest.legal`, which the policy denies, is refused although the
/// rule's own `docs.suggest` needs only approval. No trusted value of
/// `legal_folder_ids` is resolved, so whatever folder the call names, the call
/// takes the strictest effect of both capabilities. The reply tool, with no
/// condition, is held under `docs.suggest`.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_escalated_capability_the_policy_denies_is_refused_by_the_server() {
    let fx = fixture(
        "an_escalated_capability_the_policy_denies_is_refused_by_the_server",
        Some(ORG),
    );
    install(&fx, "docs-suggest", DOCS_SUGGEST_TOML);
    let state = state(&fx, &[]).await;
    seed_policy(
        &state,
        2,
        json!({
            "docs.suggest": { "effect": "approval" },
            "docs.suggest.legal": { "effect": "denied" },
        }),
    )
    .await;
    let request = |tool: &str, arguments: Value| CreateProposalRequest {
        extension: "docs-suggest".to_string(),
        tool: tool.to_string(),
        arguments,
        session_id: SESSION.to_string(),
        supporting_documents: Vec::new(),
    };
    for folder in [json!("marketing"), Value::Null] {
        let refused = hold(
            &state,
            request(
                "gdocs.suggestions.create",
                json!({ "document_id": "doc-1", "folder_id": folder, "text": "s" }),
            ),
        )
        .await
        .expect_err("the escalated capability is denied");
        fx.note(format_args!("folder {folder}: {refused:?}"));
        assert_denied(&refused, LEGAL_SUGGEST_CAP, "docs.suggest.legal", 2);
    }
    let held = hold(
        &state,
        request(
            "gdocs.comments.reply",
            json!({ "document_id": "doc-1", "folder_id": "marketing", "text": "r" }),
        ),
    )
    .await
    .expect("the reply is held under its own capability");
    assert_eq!(held.status, "proposal_queued");
    assert_eq!(listed(&state).await.len(), 1);
}

// ---------------------------------------------------------------------------
// Slice 5: the policy is consulted again before a person's approval takes
// effect and before an approved call runs (`specs/Department-SaaS-Connectors.md`
// § "Argument-conditioned selection (decision O)", "The server re-selects";
// `specs/Interactive-Login-Requests.md` APR-AREQ10, "Held steps": "A pending
// request whose capability becomes `denied` is rejected the same way [with
// the note "denied by policy, revision N"] [...] Nothing is sent").
// ---------------------------------------------------------------------------

/// Change the tenant-default workspace policy that [`seed_policy`] recorded to
/// `revision` with the admin `effects`, in place: what a later
/// `PUT /api/v1/capability-policy/workspace` leaves (a second record would not
/// be read, since a scope has one record, APR-AREQ11).
async fn change_policy(state: &AppState, revision: u64, effects: Value) {
    let tenant = tenant();
    let store = ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant);
    let rows = store
        .list(&ah_local_db::LoginRequestFilter {
            kind: Some(ah_local_db::RequestKind::CapabilityPolicy),
            ..Default::default()
        })
        .await
        .expect("the policy records");
    let row = rows
        .into_iter()
        .find(|row| {
            row.approval
                .clone()
                .and_then(|value| serde_json::from_value::<CapabilityPolicyDocument>(value).ok())
                .is_some_and(|document| {
                    document.scope == PolicyScope::Workspace && document.workspace.is_none()
                })
        })
        .expect("seed_policy recorded the workspace policy first");
    store
        .update_approval(row.id, move |_, document| {
            let mut parsed: CapabilityPolicyDocument =
                serde_json::from_value(document.clone()).expect("a policy document");
            parsed.revision = revision;
            parsed.policy.effects = serde_json::from_value(effects).expect("policy entries");
            *document = serde_json::to_value(&parsed).expect("a policy document");
            Ok(None)
        })
        .await
        .expect("the policy changed");
}

/// Assert that `proposal` was rejected by the policy at `revision`, not by a
/// person: the note APR-AREQ10 gives it, no person, a `policy:` subject, and
/// nothing sent.
fn assert_rejected_by_policy(proposal: &Proposal, revision: u64) {
    assert_eq!(proposal.status, ProposalStatus::Rejected, "{proposal:?}");
    assert_eq!(proposal.execution.state, "not_started", "{proposal:?}");
    let decision = proposal.decision.as_ref().expect("a decision is recorded");
    assert_eq!(
        decision.note.as_deref(),
        Some(format!("denied by policy, revision {revision}").as_str()),
        "{proposal:?}"
    );
    assert!(decision.person.is_none(), "no person decided: {proposal:?}");
    assert!(
        decision.subject.starts_with("policy:")
            && decision.subject.ends_with(&format!("@{revision}")),
        "{proposal:?}"
    );
    assert!(decision.credential.is_none(), "{proposal:?}");
}

/// A proposal held under `approval` whose capability the policy then denies:
/// the person's approval does not take effect. The decider is answered `403`
/// `capability-denied` naming the capability, the key and the revision; the
/// proposal is rejected by the policy with the note "denied by policy,
/// revision N" (APR-AREQ10), and the connector is never called. A person may
/// still reject a pending proposal as before, and a proposal approved while
/// the policy was `approval` ran as it always did.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_pending_proposal_whose_capability_became_denied_is_not_approved_and_never_runs() {
    let fx = fixture(
        "a_pending_proposal_whose_capability_became_denied_is_not_approved_and_never_runs",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    seed_policy(
        &state,
        1,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;

    // Under `approval`, an approval runs the call as before.
    let ran = create(&state, refund_request(json!({ "amount_usd": 5 }))).await.expect("held");
    let ran = approve(&state, owner(), &ran.id, None).await.expect("approved under approval");
    assert_eq!(ran.execution.state, "executed", "{ran:?}");
    assert_eq!(fx.stub.effect_count(), 1);

    let held = create(&state, refund_request(json!({ "amount_usd": 150 })))
        .await
        .expect("held");
    let other = create(&state, refund_request(json!({ "amount_usd": 20 }))).await.expect("held");
    change_policy(
        &state,
        2,
        json!({ "payments.refund": { "effect": "denied" } }),
    )
    .await;

    let refused = approve(&state, owner(), &held.id, Some("looks right"))
        .await
        .expect_err("the policy now denies the capability");
    fx.note(format_args!("refused: {refused:?}"));
    assert_denied(&refused, REFUND_CAP, "payments.refund", 2);
    let after = show(&state, &held.id).await;
    fx.note(format_args!("after: {after:?}"));
    assert_rejected_by_policy(&after, 2);
    let text = artifact_text(&fx, &held);
    assert!(
        text.contains("**rejected**") && text.contains("> denied by policy, revision 2"),
        "{text}"
    );
    // Decided once: approving it again is a conflict, and sends nothing.
    assert!(matches!(
        approve(&state, owner(), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));

    // A person may always reject.
    let rejected = reject(&state, owner(), &other.id, Some("not needed"))
        .await
        .expect("a rejection is not affected by the policy");
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    let decision = rejected.decision.expect("decided");
    assert_eq!(decision.note.as_deref(), Some("not needed"));
    assert_eq!(decision.subject, "owner");

    assert_eq!(
        fx.stub.effect_count(),
        1,
        "nothing more reached the connector"
    );
    assert_eq!(fx.stub.calls().len(), 1);
}

/// An approved call that has not run yet (its first send never connected) is
/// re-checked before the executor sends it again. Once the policy denies its
/// capability, it is a step "not yet run" (APR-AREQ10, "Held steps"):
/// approving again sends nothing, the decider gets `403`
/// `capability-denied`, and the proposal is rejected by the policy with the
/// note "denied by policy, revision N", so a later loosening does not run it.
/// An effect that may already have reached the receiver (`ambiguous`) is not
/// a step "not yet run": it stays `ambiguous`, its reason naming the
/// capability, and is never re-sent.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_approved_call_whose_capability_became_denied_before_it_runs_is_not_sent() {
    let fx = fixture(
        "an_approved_call_whose_capability_became_denied_before_it_runs_is_not_sent",
        None,
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "stripe.refunds.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), false),
    )];
    let broken = file_backed_state(&fx, &down).await;
    seed_policy(
        &broken,
        1,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    let held = create(&broken, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    let first = approve(&broken, owner(), &held.id, None).await.expect("decision recorded");
    assert_eq!(first.execution.state, "failed");
    assert_eq!(first.execution.retryable, Some(true));

    let healthy = file_backed_state(&fx, &refund_action(&fx, false)).await;
    change_policy(
        &healthy,
        2,
        json!({ "payments.refund": { "effect": "denied" } }),
    )
    .await;
    let refused = approve(&healthy, owner(), &held.id, None)
        .await
        .expect_err("the policy now denies the capability");
    fx.note(format_args!("refused: {refused:?}"));
    assert_denied(&refused, REFUND_CAP, "payments.refund", 2);
    let after = show(&healthy, &held.id).await;
    fx.note(format_args!("after: {after:?}"));
    assert_rejected_by_policy(&after, 2);
    let text = artifact_text(&fx, &held);
    assert!(
        text.contains("**approved**")
            && text.contains("**rejected**")
            && text.contains("> denied by policy, revision 2"),
        "{text}"
    );
    assert!(fx.stub.calls().is_empty(), "the connector was never called");

    // Rejected: a later loosening does not run it.
    change_policy(
        &healthy,
        3,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    assert!(matches!(
        approve(&healthy, owner(), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));
    assert!(fx.stub.calls().is_empty(), "the connector was never called");

    // An ambiguous effect stays ambiguous.
    let fx = fixture(
        "an_approved_call_whose_capability_became_denied_before_it_runs_is_not_sent",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    seed_policy(
        &state,
        1,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    let held = create(&state, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    fx.stub.lose_next_answers(1);
    let lost = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
    assert_eq!(lost.execution.state, "ambiguous", "{lost:?}");
    change_policy(
        &state,
        2,
        json!({ "payments.refund": { "effect": "denied" } }),
    )
    .await;
    let refused = approve(&state, owner(), &held.id, None).await.expect_err("denied");
    assert_denied(&refused, REFUND_CAP, "payments.refund", 2);
    let after = show(&state, &held.id).await;
    fx.note(format_args!("ambiguous after: {after:?}"));
    assert_eq!(after.execution.state, "ambiguous", "{after:?}");
    let reason = after.execution.reason.as_deref().expect("a reason");
    assert!(reason.contains("payments.refund"), "{reason}");
    change_policy(
        &state,
        3,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    let again = approve(&state, owner(), &held.id, None).await.expect("resumed");
    assert_eq!(again.execution.state, "ambiguous", "never re-sent blindly");
    assert_eq!(fx.stub.calls().len(), 1);
}

/// A call an earlier claim may have sent is never rejected as "nothing
/// sent", even when a later claim that never connected overwrote the
/// record's state with a retryable `failed`. Here the first claim was left by
/// a stopped server (its effect-log entry never closed), the receiver is
/// idempotent, so the next approval re-sends and the re-send never connects
/// (`dispatch_failed`). Once the policy denies the capability, the next
/// approval consults every earlier claim in the effect log: the call is kept
/// `ambiguous`, naming the capability, it is not rejected, and it is not
/// sent, then or after a loosening to a receiver registered as not
/// idempotent.
///
/// The stopped claim is written through the proposal store with a decision
/// an hour old, as `a_claim_left_by_a_stopped_server_is_recovered_from_the_database_after_a_restart`
/// does: a server cannot be stopped mid-send in process, and the store's
/// record is what a restarted server reads.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_call_an_earlier_claim_may_have_sent_is_kept_ambiguous_not_rejected() {
    use ah_extensions::proposal::{Approver, EXECUTION_CLAIM_LEASE_SECONDS, Verdict};
    use ah_rest_server::proposal_store::ProposalStore;

    let fx = fixture(
        "a_call_an_earlier_claim_may_have_sent_is_kept_ambiguous_not_rejected",
        None,
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "stripe.refunds.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), true),
    )];
    let broken = file_backed_state(&fx, &down).await;
    seed_policy(
        &broken,
        1,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    let held = create(&broken, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    let an_hour_ago = chrono::Utc::now() - chrono::Duration::hours(1);
    ProposalStore::new(&broken.db, ah_local_db::DEFAULT_TENANT_ID)
        .update(&held.id, |record| {
            record.decide(
                &Approver {
                    subject: "owner".to_string(),
                    person: None,
                },
                Verdict::Approve,
                None,
                an_hour_ago,
                EXECUTION_CLAIM_LEASE_SECONDS,
            )
        })
        .await
        .expect("store")
        .expect("decided");

    // The re-send to the idempotent receiver never connects.
    let resent = approve(&broken, owner(), &held.id, None).await.expect("resumed");
    fx.note(format_args!("resent: {resent:?}"));
    assert_eq!(resent.execution.state, "failed", "{resent:?}");
    assert_eq!(resent.execution.retryable, Some(true));

    let healthy = file_backed_state(&fx, &refund_action(&fx, true)).await;
    change_policy(
        &healthy,
        2,
        json!({ "payments.refund": { "effect": "denied" } }),
    )
    .await;
    let refused = approve(&healthy, owner(), &held.id, None).await.expect_err("denied");
    fx.note(format_args!("refused: {refused:?}"));
    assert_denied(&refused, REFUND_CAP, "payments.refund", 2);
    let after = show(&healthy, &held.id).await;
    fx.note(format_args!("after: {after:?}"));
    assert_eq!(
        after.status,
        ProposalStatus::Approved,
        "not rejected: {after:?}"
    );
    assert_eq!(after.execution.state, "ambiguous", "{after:?}");
    let reason = after.execution.reason.as_deref().expect("a reason");
    assert!(reason.contains("payments.refund"), "{reason}");
    assert!(fx.stub.calls().is_empty(), "the connector was never called");

    // Loosened, and the receiver no longer registered as idempotent: still
    // never re-sent blindly.
    change_policy(
        &healthy,
        3,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;
    let plain = file_backed_state(&fx, &refund_action(&fx, false)).await;
    let again = approve(&plain, owner(), &held.id, None).await.expect("resumed");
    assert_eq!(again.execution.state, "ambiguous", "{again:?}");
    assert!(fx.stub.calls().is_empty(), "never re-sent blindly");
}

/// The two re-checks judge an escalated call as `POST /api/v1/proposals` does
/// (slice 4): without trusted option values, under the strictest effect of
/// the rule's own capability and every `escalate` capability. A suggestion
/// held while `docs.suggest` needed approval is refused once the policy is
/// `{"docs.suggest": denied, "docs.suggest.legal": approval}`, both at the
/// decision and before an approved call runs.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_escalated_call_is_rechecked_under_the_strictest_candidate_before_it_is_approved_or_run()
{
    let fx = fixture(
        "an_escalated_call_is_rechecked_under_the_strictest_candidate_before_it_is_approved_or_run",
        None,
    );
    install(&fx, "docs-suggest", DOCS_SUGGEST_TOML);
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "gdocs.suggestions.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), false),
    )];
    let broken = file_backed_state(&fx, &down).await;
    seed_policy(
        &broken,
        1,
        json!({ "docs.suggest": { "effect": "approval" } }),
    )
    .await;
    let suggestion = || CreateProposalRequest {
        extension: "docs-suggest".to_string(),
        tool: "gdocs.suggestions.create".to_string(),
        arguments: json!({ "document_id": "doc-1", "folder_id": "marketing", "text": "s" }),
        session_id: SESSION.to_string(),
        supporting_documents: Vec::new(),
    };
    let pending = create(&broken, suggestion()).await.expect("held");
    let approved = create(&broken, suggestion()).await.expect("held");
    let first = approve(&broken, owner(), &approved.id, None).await.expect("decision recorded");
    assert_eq!(first.execution.state, "failed");
    assert_eq!(first.execution.retryable, Some(true));

    let healthy = file_backed_state(
        &fx,
        &[("gdocs.suggestions.create", action_for(&mcp(&fx), false))],
    )
    .await;
    change_policy(
        &healthy,
        2,
        json!({
            "docs.suggest": { "effect": "denied" },
            "docs.suggest.legal": { "effect": "approval" },
        }),
    )
    .await;

    let refused = approve(&healthy, owner(), &pending.id, None)
        .await
        .expect_err("the rule's own capability is denied");
    fx.note(format_args!("decision: {refused:?}"));
    assert_denied(&refused, SUGGEST_CAP, "docs.suggest", 2);
    assert_rejected_by_policy(&show(&healthy, &pending.id).await, 2);

    let refused = approve(&healthy, owner(), &approved.id, None)
        .await
        .expect_err("the rule's own capability is denied before the run");
    fx.note(format_args!("run: {refused:?}"));
    assert_denied(&refused, SUGGEST_CAP, "docs.suggest", 2);
    assert_rejected_by_policy(&show(&healthy, &approved.id).await, 2);

    // The refinement denied, the rule's own capability at approval: refused,
    // naming the refinement.
    change_policy(
        &healthy,
        3,
        json!({ "docs.suggest": { "effect": "approval" } }),
    )
    .await;
    let third = create(&healthy, suggestion()).await.expect("held under approval");
    change_policy(
        &healthy,
        4,
        json!({
            "docs.suggest": { "effect": "approval" },
            "docs.suggest.legal": { "effect": "denied" },
        }),
    )
    .await;
    let refused = approve(&healthy, owner(), &third.id, None)
        .await
        .expect_err("the refinement is denied");
    assert_denied(&refused, LEGAL_SUGGEST_CAP, "docs.suggest.legal", 4);
    assert_rejected_by_policy(&show(&healthy, &third.id).await, 4);
    assert!(fx.stub.calls().is_empty(), "the connector was never called");
}

/// The re-checks fail closed when they cannot judge the call.
///
/// - **A connector, or a write-gated rule, gone from the store.** With no
///   rule there is nothing to check the policy against, so the approval is
///   refused before anything is claimed (`404` for a connector the store no
///   longer holds, `422` for a tool it no longer holds as write-gated): the
///   proposal stays pending and nothing is sent.
/// - **A policy that cannot be read after the claim.** Nothing is sent: the
///   execution is recorded as `failed`, retryable, with a `dispatch_failed`
///   receipt whose response says the policy could not be read, the decider
///   gets the error, and approving again once the policy can be read runs
///   the call once.
///
/// The unreadable policy is a real database fault, not a stub: the policy
/// records' table (`login_requests`) is renamed away between the approval
/// that left the call unsent and the next approval, and renamed back after.
/// No other step of an approval reads that table before the claim (the
/// pre-approval check runs only on a pending proposal), so the failure lands
/// exactly at the re-check before the send.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_rechecks_fail_closed_when_the_rule_or_the_policy_cannot_be_read() {
    let fx = fixture(
        "the_rechecks_fail_closed_when_the_rule_or_the_policy_cannot_be_read",
        None,
    );
    install(&fx, "docs-suggest", DOCS_SUGGEST_TOML);
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "stripe.refunds.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), false),
    )];
    let broken = file_backed_state(&fx, &down).await;
    seed_policy(
        &broken,
        1,
        json!({ "payments.refund": { "effect": "approval" } }),
    )
    .await;

    // The connector is gone from the store.
    let suggestion = create(
        &broken,
        CreateProposalRequest {
            extension: "docs-suggest".to_string(),
            tool: "gdocs.suggestions.create".to_string(),
            arguments: json!({ "document_id": "doc-1", "folder_id": "marketing", "text": "s" }),
            session_id: SESSION.to_string(),
            supporting_documents: Vec::new(),
        },
    )
    .await
    .expect("held");
    std::fs::remove_dir_all(fx._home.path().join("extensions").join("docs-suggest")).unwrap();
    let refused = approve(&broken, owner(), &suggestion.id, None)
        .await
        .expect_err("the connector is gone");
    fx.note(format_args!("connector gone: {refused:?}"));
    assert!(matches!(refused, ServerError::NotFound(_)), "{refused:?}");
    let after = show(&broken, &suggestion.id).await;
    assert_eq!(after.status, ProposalStatus::Pending, "{after:?}");
    assert_eq!(after.execution.state, "not_started");

    // The tool is no longer write-gated (the installed copy, which overrides
    // the built-in one, now forbids it).
    let refund = create(&broken, refund_request(json!({ "amount_usd": 10 }))).await.unwrap();
    let forbidding = STRIPE_FINANCE_TOML
        .replace(
            "  { tool = \"stripe.refunds.create\", capability = \"payments.refund\", amount_field = \"$.amount_usd\", artifact_dir = \"departments/finance/outbox/refunds\" },\n",
            "",
        )
        .replace("forbidden_tools = [\n", "forbidden_tools = [\n  \"stripe.refunds.create\",\n");
    assert_ne!(forbidding, STRIPE_FINANCE_TOML);
    install(&fx, "stripe-finance", &forbidding);
    let refused = approve(&broken, owner(), &refund.id, None)
        .await
        .expect_err("the tool is no longer write-gated");
    fx.note(format_args!("rule gone: {refused:?}"));
    assert!(
        matches!(refused, ServerError::UnprocessableEntity(_)),
        "{refused:?}"
    );
    let after = show(&broken, &refund.id).await;
    assert_eq!(after.status, ProposalStatus::Pending, "{after:?}");
    assert_eq!(after.execution.state, "not_started");
    install(&fx, "stripe-finance", STRIPE_FINANCE_TOML);

    // An approved call left unsent, then a policy that cannot be read.
    let first = approve(&broken, owner(), &refund.id, None).await.expect("decision recorded");
    assert_eq!(first.execution.state, "failed");
    assert_eq!(first.execution.retryable, Some(true));
    let healthy = file_backed_state(&fx, &refund_action(&fx, false)).await;
    sqlx::query("ALTER TABLE login_requests RENAME TO login_requests_away")
        .execute(healthy.db.pool())
        .await
        .expect("the policy table renamed away");
    let refused = approve(&healthy, owner(), &refund.id, None).await;
    sqlx::query("ALTER TABLE login_requests_away RENAME TO login_requests")
        .execute(healthy.db.pool())
        .await
        .expect("the policy table restored");
    let refused = refused.expect_err("the policy cannot be read");
    fx.note(format_args!("policy unreadable: {refused:?}"));
    let after = show(&healthy, &refund.id).await;
    fx.note(format_args!("after: {after:?}"));
    assert_eq!(after.status, ProposalStatus::Approved, "{after:?}");
    assert_eq!(after.execution.state, "failed");
    assert_eq!(after.execution.retryable, Some(true), "nothing was sent");
    let receipt = after.execution.receipt.as_ref().expect("a receipt");
    assert_eq!(receipt.outcome, "dispatch_failed");
    assert!(
        receipt
            .response
            .as_str()
            .is_some_and(|why| why.contains("capability policy could not be read")),
        "{receipt:?}"
    );
    assert!(fx.stub.calls().is_empty(), "the connector was never called");

    // Once the policy can be read, approving again runs it once.
    let ran = approve(&healthy, owner(), &refund.id, None).await.expect("runs");
    assert_eq!(ran.execution.state, "executed", "{ran:?}");
    assert_eq!(fx.stub.effect_count(), 1);
}

// ---------------------------------------------------------------------------
// Operator decision Q: on a single-user server the person's UI credentials
// decide, the GUI token and the WebUI's session cookie, the cookie only under
// the SDS5 CSRF rule (`specs/Department-SaaS-Connectors.md` § Approval
// Proposals, "The WebUI decides as the local owner"; REST-Service/API.md
// § Proposals). The cookie's premise, that no sandbox can read it, is the
// Linux sandbox's masking of the browsers' profiles, proven by
// `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`.
//
// These run the real server over loopback HTTP, so the data-auth middleware,
// the tenant middleware and the handlers decide together, as for the WebUI.
// The person's UI credentials are minted as the control socket mints them
// (`UiAuth::mint`), and the WebUI session is the real one-time login exchange.

/// A server for `state` on a loopback port: its base URL, and the task that
/// serves it (aborted by the caller).
async fn serve(state: AppState) -> (String, tokio::task::JoinHandle<()>) {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse().expect("a loopback address");
    let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (base, handle)
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// Sign the WebUI in as `ah webui --open` does: redeem a login code for the
/// `ah_ui_session` cookie. Returns the `name=value` pair.
async fn webui_session_cookie(state: &AppState, base: &str) -> String {
    let code = state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::LoginCode)
        .expect("mint a login code");
    let login = http()
        .get(format!(
            "{base}{}?code={code}",
            ah_rest_server::data_auth::UI_LOGIN_PATH
        ))
        .send()
        .await
        .expect("login exchange");
    assert_eq!(login.status(), reqwest::StatusCode::SEE_OTHER);
    let set_cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("the exchange sets the session cookie")
        .to_string();
    set_cookie.split(';').next().expect("name=value").trim().to_string()
}

/// `POST /api/v1/proposals/{id}/{verdict}` with `headers`, answering the status
/// and the body.
async fn decide_over_http(
    base: &str,
    id: &str,
    verdict: &str,
    note: Option<&str>,
    headers: &[(&str, &str)],
) -> (reqwest::StatusCode, String) {
    let mut request = http()
        .post(format!("{base}/api/v1/proposals/{id}/{verdict}"))
        .json(&json!({ "note": note }));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.expect("decide");
    let status = response.status();
    (status, response.text().await.expect("body"))
}

/// On a single-user server the GUI token decides a proposal, and so does the
/// WebUI's session cookie with the full proof of the WebUI's own page
/// (`Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`); each
/// decision records which proof decided. The cookie without that proof
/// (alone, with one header only, on a same-site or cross-site fetch, with a
/// foreign requested-with value), a forged cookie, a forged token, the
/// headers without a cookie and no credential at all are refused, change
/// nothing and run nothing; the approver credential still decides.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_webui_credentials_decide_a_proposal_and_the_cookie_needs_the_csrf_proof() {
    let fx = fixture(
        "the_webui_credentials_decide_a_proposal_and_the_cookie_needs_the_csrf_proof",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let mut held = Vec::new();
    for charge in [
        "ch_token_reject",
        "ch_token",
        "ch_approver",
        "ch_cookie_reject",
        "ch_cookie",
    ] {
        let proposal = create(
            &state,
            refund_request(json!({ "amount_usd": 150, "charge": charge })),
        )
        .await
        .expect("held");
        held.push(proposal.id);
    }
    let (base, server) = serve(state.clone()).await;
    let cookie = webui_session_cookie(&state, &base).await;
    let gui_token = state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("mint a GUI token");
    let gui_authorization = format!("AhUiToken {gui_token}");
    let approver = owner_headers(&state)
        .get(APPROVER_HEADER)
        .and_then(|value| value.to_str().ok())
        .expect("the approver credential")
        .to_string();
    fx.note(format_args!("server: {base}; held: {held:?}"));

    // Refused: the cookie without the WebUI's proof, each with a reason that
    // names the cookie and the rule; and nothing, a forged token and the
    // WebUI headers without a cookie.
    let forged = "AhUiToken not-a-token".to_string();
    let cookie_refusals: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("cookie alone", vec![("cookie", cookie.as_str())]),
        (
            "cookie, same-origin, no requested-with",
            vec![
                ("cookie", cookie.as_str()),
                ("sec-fetch-site", "same-origin"),
            ],
        ),
        (
            "cookie, requested-with, no fetch metadata",
            vec![
                ("cookie", cookie.as_str()),
                ("x-ah-requested-with", "webui"),
            ],
        ),
        (
            "cookie, requested-with, same-site",
            vec![
                ("cookie", cookie.as_str()),
                ("sec-fetch-site", "same-site"),
                ("x-ah-requested-with", "webui"),
            ],
        ),
        (
            "cookie, requested-with, cross-site",
            vec![
                ("cookie", cookie.as_str()),
                ("sec-fetch-site", "cross-site"),
                ("x-ah-requested-with", "webui"),
            ],
        ),
        (
            "cookie, same-origin, foreign requested-with",
            vec![
                ("cookie", cookie.as_str()),
                ("sec-fetch-site", "same-origin"),
                ("x-ah-requested-with", "XMLHttpRequest"),
            ],
        ),
        (
            "forged cookie with the WebUI headers",
            vec![
                ("cookie", "ah_ui_session=forged"),
                ("sec-fetch-site", "same-origin"),
                ("x-ah-requested-with", "webui"),
            ],
        ),
    ];
    for (label, headers) in &cookie_refusals {
        for (verdict, note) in [("approve", None), ("reject", Some("no"))] {
            let (status, body) = decide_over_http(&base, &held[0], verdict, note, headers).await;
            fx.note(format_args!("{label} {verdict}: {status} {body}"));
            assert_eq!(
                status,
                reqwest::StatusCode::FORBIDDEN,
                "{label} {verdict} must be refused: {body}"
            );
            // A request a browser marks cross-site or same-site is refused
            // before the route by the server's Origin check (its own problem
            // type); the route's refusal names the cookie and its rule.
            let marked_by_another_site = headers.iter().any(|(name, value)| {
                *name == "sec-fetch-site" && matches!(*value, "cross-site" | "same-site")
            });
            if marked_by_another_site {
                assert!(
                    body.contains("errors/cross-origin-request"),
                    "{label} {verdict}: refused by the Origin check: {body}"
                );
            } else {
                assert!(
                    body.contains("ah_ui_session") && body.contains("X-AH-Requested-With: webui"),
                    "{label} {verdict}: the refusal names the cookie and the rule: {body}"
                );
            }
        }
    }
    let other_refusals: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("no credential", vec![]),
        ("forged GUI token", vec![("authorization", forged.as_str())]),
        (
            "WebUI headers without the cookie",
            vec![
                ("sec-fetch-site", "same-origin"),
                ("x-ah-requested-with", "webui"),
            ],
        ),
    ];
    for (label, headers) in &other_refusals {
        for (verdict, note) in [("approve", None), ("reject", Some("no"))] {
            let (status, body) = decide_over_http(&base, &held[0], verdict, note, headers).await;
            fx.note(format_args!("{label} {verdict}: {status} {body}"));
            assert!(
                status == reqwest::StatusCode::FORBIDDEN
                    || status == reqwest::StatusCode::UNAUTHORIZED,
                "{label} {verdict} must be refused: {status} {body}"
            );
        }
    }
    for id in &held {
        assert_eq!(show(&state, id).await.status, ProposalStatus::Pending);
    }
    assert!(
        fx.stub.calls().is_empty(),
        "no refused decision ran anything"
    );

    // The Electron GUI's token rejects, with feedback ...
    let token = [("authorization", gui_authorization.as_str())];
    let (status, body) = decide_over_http(
        &base,
        &held[0],
        "reject",
        Some("Refund the original card instead"),
        &token,
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let rejected: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    let decision = rejected.decision.expect("decided");
    assert_eq!(decision.subject, "owner");
    assert_eq!(decision.credential.as_deref(), Some("gui_token"));
    assert_eq!(
        decision.note.as_deref(),
        Some("Refund the original card instead")
    );
    let artifact = artifact_text(&fx, &show(&state, &held[0]).await);
    assert!(artifact.contains("`gui_token`"), "{artifact}");
    assert!(
        artifact.contains("Refund the original card instead"),
        "{artifact}"
    );
    assert!(fx.stub.calls().is_empty(), "a rejection runs nothing");

    // ... and approves, which runs the held call once.
    let (status, body) = decide_over_http(&base, &held[1], "approve", None, &token).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let approved: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(approved.status, ProposalStatus::Approved);
    assert_eq!(
        approved.decision.and_then(|d| d.credential).as_deref(),
        Some("gui_token")
    );
    assert_eq!(fx.stub.calls().len(), 1);

    // The approver credential still decides, and says so.
    let (status, body) = decide_over_http(
        &base,
        &held[2],
        "approve",
        None,
        &[(APPROVER_HEADER, approver.as_str())],
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let approved: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(
        approved.decision.and_then(|d| d.credential).as_deref(),
        Some("approver_token")
    );
    assert_eq!(fx.stub.calls().len(), 2);

    // The WebUI's live cookie from the WebUI's own page rejects, with
    // feedback, and approves, which runs the held call once.
    let webui = [
        ("cookie", cookie.as_str()),
        ("sec-fetch-site", "same-origin"),
        ("x-ah-requested-with", "webui"),
    ];
    let (status, body) =
        decide_over_http(&base, &held[3], "reject", Some("Wrong customer"), &webui).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let rejected: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    let decision = rejected.decision.expect("decided");
    assert_eq!(decision.subject, "owner");
    assert_eq!(decision.credential.as_deref(), Some("webui_session"));
    assert_eq!(decision.note.as_deref(), Some("Wrong customer"));
    let artifact = artifact_text(&fx, &show(&state, &held[3]).await);
    assert!(artifact.contains("`webui_session`"), "{artifact}");
    assert_eq!(fx.stub.calls().len(), 2, "a rejection runs nothing");
    let (status, body) = decide_over_http(&base, &held[4], "approve", None, &webui).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let approved: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(approved.status, ProposalStatus::Approved);
    assert_eq!(
        approved.decision.and_then(|d| d.credential).as_deref(),
        Some("webui_session")
    );
    assert_eq!(fx.stub.calls().len(), 3);

    // A decided proposal stays decided whatever credential is presented.
    for headers in [&token[..], &webui[..]] {
        let (status, body) = decide_over_http(&base, &held[0], "approve", None, headers).await;
        assert_eq!(status, reqwest::StatusCode::CONFLICT, "{body}");
    }
    assert_eq!(fx.stub.calls().len(), 3);
    server.abort();
}

/// With REST authentication configured, a single-user server still admits the
/// person's UI credentials' decisions (they are the deployment owner's, as on
/// the data endpoints): the GUI token, and the WebUI's cookie with the CSRF
/// proof. An unauthenticated decision and the cookie without
/// `X-AH-Requested-With` (which the hub's own cookie rule, Self-Hosted-Fleet
/// § 3.9, would otherwise let through on a same-origin `POST`) are refused.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_single_user_server_with_rest_authentication_admits_the_webui_credentials_decisions() {
    let fx = fixture(
        "a_single_user_server_with_rest_authentication_admits_the_webui_credentials_decisions",
        None,
    );
    let mut state = state(&fx, &refund_action(&fx, false)).await;
    let mut held = Vec::new();
    for charge in ["ch_rest_cookie", "ch_rest_token"] {
        let proposal = create(
            &state,
            refund_request(json!({ "amount_usd": 20, "charge": charge })),
        )
        .await
        .expect("held");
        held.push(proposal.id);
    }
    state.config.api_key = Some("rest-api-key-for-this-test-only".to_string());
    let (base, server) = serve(state.clone()).await;

    let (status, body) = decide_over_http(&base, &held[0], "approve", None, &[]).await;
    assert!(
        status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN,
        "{status} {body}"
    );
    let cookie = webui_session_cookie(&state, &base).await;
    let (status, body) = decide_over_http(
        &base,
        &held[0],
        "approve",
        None,
        &[
            ("cookie", cookie.as_str()),
            ("sec-fetch-site", "same-origin"),
        ],
    )
    .await;
    assert!(
        status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN,
        "the cookie without X-AH-Requested-With must not decide: {status} {body}"
    );
    assert_eq!(show(&state, &held[0]).await.status, ProposalStatus::Pending);
    assert!(fx.stub.calls().is_empty());

    let (status, body) = decide_over_http(
        &base,
        &held[0],
        "approve",
        None,
        &[
            ("cookie", cookie.as_str()),
            ("sec-fetch-site", "same-origin"),
            ("x-ah-requested-with", "webui"),
        ],
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    let approved: Proposal = serde_json::from_str(&body).expect("a proposal");
    assert_eq!(
        approved.decision.and_then(|d| d.credential).as_deref(),
        Some("webui_session")
    );
    assert_eq!(fx.stub.calls().len(), 1);

    let gui_token = state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("mint a GUI token");
    let (status, body) = decide_over_http(
        &base,
        &held[1],
        "approve",
        None,
        &[("authorization", format!("AhUiToken {gui_token}").as_str())],
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert_eq!(fx.stub.calls().len(), 2);
    server.abort();
}

/// A multi-tenant server serves no proposals: a decision is `404` even with a
/// valid GUI token or a live WebUI cookie with the CSRF proof, and neither is
/// a proposal-decision credential there at all
/// (`proposal_decision_ui_credential`), while the same credentials are on a
/// single-user server.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_multi_tenant_server_refuses_a_decision_with_the_webui_credentials() {
    use ah_rest_server::data_auth::{
        ProposalDecisionUiCredential, proposal_decision_ui_credential,
    };
    let fx = fixture(
        "a_multi_tenant_server_refuses_a_decision_with_the_webui_credentials",
        None,
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state, refund_request(json!({ "amount_usd": 5 }))).await.expect("held");
    let mut multi = state.clone();
    multi.config.deployment_mode = ah_rest_server::config::DeploymentMode::MultiTenant;
    let token = multi
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("mint a GUI token");
    let code = multi
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::LoginCode)
        .expect("mint a login code");
    let (session, _) = multi
        .ui_auth
        .exchange_login_code(&code)
        .await
        .expect("exchange")
        .expect("a WebUI session");
    let mut token_headers = HeaderMap::new();
    token_headers.insert(
        axum::http::header::AUTHORIZATION,
        format!("AhUiToken {token}").parse().unwrap(),
    );
    let mut cookie_headers = HeaderMap::new();
    cookie_headers.insert(
        axum::http::header::COOKIE,
        format!("ah_ui_session={session}").parse().unwrap(),
    );
    cookie_headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
    cookie_headers.insert("x-ah-requested-with", "webui".parse().unwrap());

    // The control: on a single-user server both are credentials.
    assert!(matches!(
        proposal_decision_ui_credential(&state, &token_headers),
        Some(ProposalDecisionUiCredential::GuiToken(_))
    ));
    assert!(matches!(
        proposal_decision_ui_credential(&state, &cookie_headers),
        Some(ProposalDecisionUiCredential::WebuiSession(_))
    ));
    for headers in [&token_headers, &cookie_headers] {
        assert_eq!(
            proposal_decision_ui_credential(&multi, headers),
            None,
            "a multi-tenant server takes no local UI credential: {headers:?}"
        );
        let approve = approve_proposal(
            Extension(tenant()),
            Extension(owner()),
            State(multi.clone()),
            headers.clone(),
            Path(held.id.clone()),
            None,
        )
        .await;
        assert!(
            matches!(approve, Err(ServerError::NotFound(_))),
            "{approve:?}"
        );
        let reject = reject_proposal(
            Extension(tenant()),
            Extension(owner()),
            State(multi.clone()),
            headers.clone(),
            Path(held.id.clone()),
            Some(Json(DecideProposalRequest {
                note: Some("no".to_string()),
            })),
        )
        .await;
        assert!(
            matches!(reject, Err(ServerError::NotFound(_))),
            "{reject:?}"
        );
    }
    assert_eq!(show(&state, &held.id).await.status, ProposalStatus::Pending);
    assert!(fx.stub.calls().is_empty());
}

// ---------------------------------------------------------------------------
// Department SaaS Connectors M7e: approved calls against a stdio connector
// ---------------------------------------------------------------------------
//
// What is a stand-in here, and why (beyond the module header's list):
//
// - **The server's `ah` is a stand-in** (`AH_BIN`, the production seam that
//   names the `ah` a server runs): a script that records how it was started
//   and the plan it was handed, then starts the plan's command with the plan's
//   environment and the executor credentials' placeholders, **unsandboxed and
//   with no broker**. This crate's tests cannot build the `ah` binary, and
//   the claims here are the server's half: which command an approval starts,
//   from where, with which plan and session profile, how often, and how the
//   outcome is recorded. The real `ah extensions connector-call` (the new
//   sandbox, the call's broker, the executor credential) runs end to end in
//   `crates/ah-cli/tests/connector_approved_call.rs`.
// - **The connector's stdio server is a recording script** that logs every
//   line it receives and, as a mode file says, answers, dies after reading
//   the call, or exits before answering `initialize`: the claims are what the
//   server sent it and how its behaviour is classified.
//
// Unix only, every item: both stand-ins are `#!python3` scripts made
// executable by mode, and the server's stdio executor is itself Unix only
// (off Unix an approved call is `dispatch_failed` without starting anything).

/// The stdio connector the M7e tests install in the server's store.
#[cfg(unix)]
const LEDGER_CONNECTOR: &str = "ledger-stdio";

/// Restores `AH_BIN` when dropped (tests holding it are `serial(env)`).
#[cfg(unix)]
struct AhBinGuard(Option<std::ffi::OsString>);

#[cfg(unix)]
impl Drop for AhBinGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(previous) => unsafe { std::env::set_var("AH_BIN", previous) },
            None => unsafe { std::env::remove_var("AH_BIN") },
        }
    }
}

/// The stand-in for the server's `ah extensions connector-call`: records its
/// arguments, whether it was handed launch secrets, and the plan, then runs
/// the plan's command (see the section header for why it does not sandbox).
#[cfg(unix)]
const FAKE_AH: &str = r#"
import json, os, sys
LOG = '{log}'
argv = sys.argv[1:]
plan_path = argv[argv.index('--plan') + 1]
plan = json.load(open(plan_path))
with open(LOG, 'a') as f:
    f.write(json.dumps({'argv': argv, 'cwd': os.getcwd(), 'plan': plan,
                        'secrets_fd': os.environ.get('AH_LAUNCH_SECRETS_FD')}) + '\n')
env = {'PATH': os.environ.get('PATH', '')}
env.update(plan.get('env') or {})
for binding in plan.get('credentials') or []:
    env[binding['env']] = 'ah_broker_ref:%s:%s' % (binding['service'], binding['credential'])
os.execve(plan['command'], [plan['command']] + list(plan['args']), env)
"#;

/// The recording stdio connector. Its mode file says what it does with a
/// call: `answer`, `die` (read it, exit without answering) or `nostart`
/// (exit before answering `initialize`).
#[cfg(unix)]
const RECORDING_CONNECTOR: &str = r#"
import json, os, sys
LOG = os.environ['LEDGER_LOG']
mode = open(os.environ['LEDGER_MODE_FILE']).read().strip()
def log(entry):
    with open(LOG, 'a') as f:
        f.write(json.dumps(entry) + '\n')
def out(message):
    sys.stdout.write(json.dumps(message) + '\n')
    sys.stdout.flush()
log({'started': sys.argv[1:], 'mode': mode})
if mode == 'nostart':
    sys.exit(3)
for line in sys.stdin:
    message = json.loads(line)
    log({'received': message})
    if message.get('method') == 'initialize':
        out({'jsonrpc': '2.0', 'id': message['id'], 'result': {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'ledger', 'version': '0'}}})
    elif message.get('method') == 'tools/call':
        if mode == 'die':
            sys.exit(0)
        out({'jsonrpc': '2.0', 'id': message['id'], 'result': {'content': [{'type': 'text', 'text': 'refunded'}], 'isError': False}})
"#;

/// The stand-ins' paths and logs.
#[cfg(unix)]
struct StdioConnector {
    _guard: AhBinGuard,
    fake_ah_log: std::path::PathBuf,
    connector_log: std::path::PathBuf,
    mode_file: std::path::PathBuf,
    workspace_log: std::path::PathBuf,
}

#[cfg(unix)]
impl StdioConnector {
    fn set_mode(&self, mode: &str) {
        std::fs::write(&self.mode_file, mode).unwrap();
    }

    fn lines(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON log line"))
            .collect()
    }

    /// Every start of the server's `ah extensions connector-call`.
    fn launches(&self) -> Vec<Value> {
        Self::lines(&self.fake_ah_log)
    }

    /// Every `tools/call` the connector received.
    fn calls(&self) -> Vec<Value> {
        Self::lines(&self.connector_log)
            .into_iter()
            .filter_map(|entry| entry.get("received").cloned())
            .filter(|message| message["method"] == "tools/call")
            .collect()
    }
}

#[cfg(unix)]
fn python3_path() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file())
        .expect("python3 on PATH for the stdio stand-ins")
}

#[cfg(unix)]
fn write_python(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, format!("#!{}\n{body}", python3_path().display())).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Install the recording connector in the server's store (`$AH_HOME`), a
/// **different** manifest of the same name in the session's workspace (which
/// the server must never run), and the stand-in `ah` as `AH_BIN`.
#[cfg(unix)]
fn stdio_connector(fx: &Fixture, mode: &str) -> StdioConnector {
    let home = fx._home.path();
    let bin = home.join("m7e-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake_ah_log = home.join("fake-ah.log");
    let connector_log = home.join("connector.log");
    let workspace_log = home.join("workspace-connector.log");
    let mode_file = home.join("connector.mode");
    std::fs::write(&mode_file, mode).unwrap();
    let fake_ah = bin.join("ah");
    write_python(
        &fake_ah,
        &FAKE_AH.replace("{log}", &fake_ah_log.display().to_string()),
    );
    let server = bin.join("ledger-server");
    write_python(&server, RECORDING_CONNECTOR);
    let manifest = |command: &std::path::Path, log: &std::path::Path| {
        format!(
            r#"name = "{LEDGER_CONNECTOR}"
version = "1.0.0"
description = "M7e recording stdio connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "ledger"
type = "stdio"
command = "{command}"
args = ["--mode", "${{options.mode}}"]
env = {{ LEDGER_LOG = "{log}", LEDGER_MODE_FILE = "{mode}" }}

[[options]]
key = "mode"
type = "string"
default = "write-gated"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.ledger.test"]
read_only_tools = [{{ tool = "ledger.balance.get", capability = "ledger.read" }}]
write_gated_tools = [
  {{ tool = "ledger.refunds.create", capability = "payments.refund", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" }},
  {{ tool = "ledger.notes.update", capability = "ledger.categorize", artifact_dir = "departments/finance/outbox/notes", idempotent = true }},
]
"#,
            command = command.display(),
            log = log.display(),
            mode = mode_file.display(),
        )
    };
    let store = home.join("extensions").join(LEDGER_CONNECTOR);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("extension.toml"),
        manifest(&server, &connector_log),
    )
    .unwrap();
    // The workspace's own copy names another program and another log: a
    // server that ran it would leave a trace there.
    let other = bin.join("workspace-ledger-server");
    write_python(&other, RECORDING_CONNECTOR);
    for dir in [".agents/extensions", ".ah/org/extensions", ".ah/extensions"] {
        let dir = fx.workspace.path().join(dir).join(LEDGER_CONNECTOR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.toml"), manifest(&other, &workspace_log)).unwrap();
    }
    let guard = AhBinGuard(std::env::var_os("AH_BIN"));
    unsafe { std::env::set_var("AH_BIN", &fake_ah) };
    fx.note(format_args!(
        "M7e stand-ins: ah {}, connector {}, workspace copy {}",
        fake_ah.display(),
        server.display(),
        other.display()
    ));
    StdioConnector {
        _guard: guard,
        fake_ah_log,
        connector_log,
        mode_file,
        workspace_log,
    }
}

#[cfg(unix)]
fn ledger_request(tool: &str, arguments: Value) -> CreateProposalRequest {
    CreateProposalRequest {
        extension: LEDGER_CONNECTOR.to_string(),
        tool: tool.to_string(),
        arguments,
        session_id: SESSION.to_string(),
        supporting_documents: vec![],
    }
}

/// A server with no integration action registered, and [`SESSION`] recorded
/// with a sandbox profile (static posture, containers allowed).
#[cfg(unix)]
async fn stdio_state(fx: &Fixture) -> AppState {
    let state = server_over(fx, &[], ":memory:").await;
    let mut record = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-20T00:00:00Z");
    record.workspace_path = Some(fx.workspace.path().to_string_lossy().into_owned());
    record.runtime_config =
        Some(json!({ "sandbox": { "mode": "static", "containers": true } }).to_string());
    ah_local_db::SessionStore::for_database(&state.db, &tenant())
        .insert(&record)
        .await
        .expect("session row");
    state
}

/// Department SaaS Connectors M7e: with no integration action registered,
/// approving a held refund runs it once through the connector's stdio server,
/// which the server starts from its **own** store's manifest (never the
/// workspace's copy) through its `ah extensions connector-call`, with a plan
/// carrying the session's sandbox profile; the call carries the proposal id
/// as its JSON-RPC id and idempotency key. A replay is `409` and starts
/// nothing; of two concurrent approvals one wins and the call runs once.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn approving_a_proposal_for_a_stdio_connector_runs_the_call_once() {
    let fx = fixture(
        "approving_a_proposal_for_a_stdio_connector_runs_the_call_once",
        None,
    );
    let connector = stdio_connector(&fx, "answer");
    let state = stdio_state(&fx).await;

    let held = create(
        &state,
        ledger_request(
            "ledger.refunds.create",
            json!({ "amount_usd": 75, "charge": "ch_9" }),
        ),
    )
    .await
    .expect("held");
    fx.note(format_args!("held: {held:?}"));
    assert!(connector.launches().is_empty(), "holding runs nothing");

    let done = approve(&state, owner(), &held.id, None).await.expect("approved");
    fx.note(format_args!("done: {done:?}"));
    fx.note(format_args!("launches: {:#?}", connector.launches()));
    assert_eq!(done.execution.state, "executed", "{done:?}");
    let receipt = done.execution.receipt.as_ref().expect("a receipt");
    assert_eq!(receipt.outcome, "effect_performed");
    assert_eq!(receipt.status, None, "a stdio receipt has no HTTP status");
    assert_eq!(receipt.idempotency_key, held.id);

    // One start of the server's `ah`, with the plan from the server's store.
    let launches = connector.launches();
    assert_eq!(launches.len(), 1, "{launches:#?}");
    let launch = &launches[0];
    assert_eq!(launch["argv"][0], "extensions");
    assert_eq!(launch["argv"][1], "connector-call");
    assert_eq!(launch["argv"][2], "--plan");
    // The plan is written inside the connector proposal directory, which
    // every sandbox hides, so no session can read or rewrite it; its run
    // directory is removed once the attempt ends.
    let calls_dir = state
        .config
        .connector_proposals_dir
        .clone()
        .expect("a proposal dir")
        .join("calls");
    let plan_path = std::path::PathBuf::from(launch["argv"][3].as_str().expect("a plan path"));
    assert_eq!(
        plan_path.parent().and_then(std::path::Path::parent),
        Some(calls_dir.as_path()),
        "the plan's run directory: {}",
        plan_path.display()
    );
    assert!(
        !plan_path.parent().unwrap().exists(),
        "the run directory remains"
    );
    let plan = &launch["plan"];
    assert_eq!(plan["connector"], LEDGER_CONNECTOR);
    // The approved proposal keys the call: the executor hands the connector
    // this key as its approved call (AH_CONNECTOR_APPROVED_CALL).
    assert_eq!(plan["idempotency_key"], json!(held.id));
    assert!(
        plan["command"].as_str().unwrap().ends_with("/m7e-bin/ledger-server"),
        "the store's command: {plan}"
    );
    assert_eq!(plan["args"], json!(["--mode", "write-gated"]));
    assert_eq!(
        plan["sandbox"],
        json!({ "static_mode": true, "allow_containers": true, "allow_kvm": false }),
        "the session's recorded sandbox profile"
    );
    assert!(
        !connector.workspace_log.exists(),
        "the workspace's copy of the connector never ran"
    );
    assert!(
        launch["secrets_fd"].is_null(),
        "nothing to hand over: the connector declares no executor credential"
    );

    // The connector saw initialize and exactly one call, keyed by the proposal.
    let calls = connector.calls();
    assert_eq!(calls.len(), 1, "{calls:#?}");
    assert_eq!(calls[0]["id"], held.id);
    assert_eq!(calls[0]["params"]["name"], "ledger.refunds.create");
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({ "amount_usd": 75, "charge": "ch_9" })
    );
    assert_eq!(
        calls[0]["params"]["_meta"][ah_extensions::approved_call::IDEMPOTENCY_META_KEY],
        held.id
    );
    let artifact = artifact_text(&fx, &held);
    assert!(artifact.contains("## Execution receipt") && artifact.contains("`effect_performed`"));

    // A replay is refused and starts nothing.
    assert!(matches!(
        approve(&state, owner(), &held.id, None).await,
        Err(ServerError::Conflict(_))
    ));
    assert_eq!(connector.launches().len(), 1);
    assert_eq!(connector.calls().len(), 1);

    // Two concurrent approvals of a fresh proposal: one claim, one call.
    let second = create(
        &state,
        ledger_request("ledger.refunds.create", json!({ "amount_usd": 5 })),
    )
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        approve(&state, owner(), &second.id, None),
        approve(&state, owner(), &second.id, None)
    );
    fx.note(format_args!("concurrent: {a:?} {b:?}"));
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "{a:?} {b:?}"
    );
    let second_calls: Vec<Value> =
        connector.calls().into_iter().filter(|call| call["id"] == second.id).collect();
    assert_eq!(second_calls.len(), 1, "one more call, not two");
    assert_eq!(connector.launches().len(), 2);
}

/// Department SaaS Connectors M7e: a connector that reads the call and exits
/// without answering leaves the proposal `ambiguous`, and approving it again
/// starts nothing; a connector whose tool rule declares `idempotent = true` is
/// re-sent under the same key (three sends in all), and one that never
/// answered `initialize` is `dispatch_failed` and retried by approving again.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn a_stdio_connector_that_dies_after_the_call_is_ambiguous_and_never_resent() {
    let fx = fixture(
        "a_stdio_connector_that_dies_after_the_call_is_ambiguous_and_never_resent",
        None,
    );
    let connector = stdio_connector(&fx, "die");
    let state = stdio_state(&fx).await;

    let held = create(
        &state,
        ledger_request("ledger.refunds.create", json!({ "amount_usd": 10 })),
    )
    .await
    .unwrap();
    let done = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.execution.state, "ambiguous", "{done:?}");
    assert!(done.execution.reason.is_some());
    assert_eq!(connector.calls().len(), 1, "the call was written once");
    assert_eq!(connector.launches().len(), 1);

    let again = approve(&state, owner(), &held.id, None).await.expect("resumed");
    fx.note(format_args!("again: {again:?}"));
    assert_eq!(again.execution.state, "ambiguous");
    assert_eq!(
        connector.launches().len(),
        1,
        "approving again starts nothing for a non-idempotent connector"
    );
    assert_eq!(connector.calls().len(), 1, "and sends nothing");

    // A tool the connector declares idempotent: re-sent under the same key.
    let notes = create(
        &state,
        ledger_request("ledger.notes.update", json!({ "note": "n" })),
    )
    .await
    .unwrap();
    let resent = approve(&state, owner(), &notes.id, None).await.expect("decision recorded");
    fx.note(format_args!("resent: {resent:?}"));
    assert_eq!(resent.execution.state, "ambiguous", "{resent:?}");
    let note_calls: Vec<Value> =
        connector.calls().into_iter().filter(|call| call["id"] == notes.id).collect();
    assert_eq!(
        note_calls.len(),
        3,
        "three sends under one key: {note_calls:#?}"
    );
    assert!(note_calls.iter().all(|call| {
        call["params"]["_meta"][ah_extensions::approved_call::IDEMPOTENCY_META_KEY] == notes.id
    }));

    // A server that never answers initialize received nothing: retryable.
    connector.set_mode("nostart");
    let third = create(
        &state,
        ledger_request("ledger.refunds.create", json!({ "amount_usd": 3 })),
    )
    .await
    .unwrap();
    let failed = approve(&state, owner(), &third.id, None).await.expect("decision recorded");
    fx.note(format_args!("failed: {failed:?}"));
    assert_eq!(failed.execution.state, "failed");
    assert_eq!(failed.execution.retryable, Some(true));
    assert_eq!(
        failed.execution.receipt.as_ref().unwrap().outcome,
        "dispatch_failed"
    );
    connector.set_mode("answer");
    let retried = approve(&state, owner(), &third.id, None).await.expect("retried");
    fx.note(format_args!("retried: {retried:?}"));
    assert_eq!(retried.execution.state, "executed");
    assert_eq!(retried.execution.receipt.as_ref().unwrap().attempts, 2);
    let third_calls = connector.calls().into_iter().filter(|call| call["id"] == third.id).count();
    assert_eq!(third_calls, 1);
}

/// Department SaaS Connectors M7e: a connector whose only server is `http`
/// (or which declares none the executor can start) is refused before
/// anything is claimed, when no integration action is registered.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn an_approval_with_no_action_and_no_stdio_server_is_refused_unclaimed() {
    let fx = fixture(
        "an_approval_with_no_action_and_no_stdio_server_is_refused_unclaimed",
        None,
    );
    let connector = stdio_connector(&fx, "answer");
    let store = fx._home.path().join("extensions").join(LEDGER_CONNECTOR).join("extension.toml");
    let text = std::fs::read_to_string(&store).unwrap();
    let start = text.find("[[mcp_servers]]").unwrap();
    let end = text.find("[[options]]").unwrap();
    let http = format!(
        "{}[[mcp_servers]]\nname = \"ledger\"\ntype = \"http\"\nurl = \"https://mcp.ledger.test/mcp\"\n\n{}",
        &text[..start],
        &text[end..]
    );
    std::fs::write(&store, http).unwrap();
    let state = stdio_state(&fx).await;
    let held = create(
        &state,
        ledger_request("ledger.refunds.create", json!({ "amount_usd": 1 })),
    )
    .await
    .unwrap();
    let refused = approve(&state, owner(), &held.id, None).await;
    fx.note(format_args!("refused: {refused:?}"));
    assert!(
        matches!(&refused, Err(ServerError::UnprocessableEntity(why)) if why.contains("no stdio MCP server")),
        "{refused:?}"
    );
    assert_eq!(show(&state, &held.id).await.status, ProposalStatus::Pending);
    assert!(connector.launches().is_empty());
}

// ---------------------------------------------------------------------------
// M7b: a decider's principal resolves to a person through the identity chain
// (`specs/Organizational-Context.md` § Identity-resolution chain): the account
// match first, then the principal's active chat bindings in the caller's
// tenant.

/// [`ORG`] plus `cora`, a finance lead known only by her Slack id: no
/// `ah_user_ids` entry names her, so only a chat binding can resolve a
/// principal to her.
fn org_with_chat_person() -> String {
    format!(
        "{ORG}\n[[people]]\nid = \"cora\"\nroles = [\"finance_lead\"]\nchat = {{ slack = \"U0CORA\" }}\n"
    )
}

/// A tenant other than the single-user default one.
const FOREIGN_TENANT: &str = "11111111-1111-1111-1111-111111111111";

/// Record a chat binding in the server's own database, as the bot manager does
/// when a person binds a chat account.
async fn bind_slack(state: &AppState, slack_id: &str, org_id: &str, account: &str) {
    ah_bot_manager::ChatBindingStore::new(state.db.clone())
        .upsert("slack", slack_id, "C0CHAT", org_id, account)
        .await
        .expect("chat binding");
}

/// A signed-in principal that no `ah_user_ids` lists, but whose active chat
/// binding in this tenant matches a person's `[[people]].chat`, decides as that
/// person: within her envelope the approval runs the held call once.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_principal_known_only_by_a_chat_binding_decides_as_that_person() {
    let org = org_with_chat_person();
    let fx = fixture(
        "a_principal_known_only_by_a_chat_binding_decides_as_that_person",
        Some(&org),
    );
    let state = state(&fx, &refund_action(&fx, false)).await;
    bind_slack(
        &state,
        "U0CORA",
        ah_local_db::DEFAULT_TENANT_ID,
        "acct-cora",
    )
    .await;

    // $150 is within the finance lead's $200 envelope.
    let held = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let done = approve(&state, principal("acct-cora"), &held.id, None)
        .await
        .expect("cora approves through her chat binding");
    fx.note(format_args!("done: {done:?}"));
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(done.execution.state, "executed");
    let decision = done.decision.as_ref().expect("a recorded decision");
    assert_eq!(decision.person.as_deref(), Some("cora"));
    assert_eq!(fx.stub.effect_count(), 1, "the effect ran exactly once");
    assert_eq!(fx.stub.calls().len(), 1);
}

/// A revoked binding, and an active binding recorded for another tenant, map
/// the principal to nobody: each decision is `403` and the proposal stays as
/// it was in the store.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_inactive_or_foreign_tenant_chat_binding_decides_nothing() {
    let org = org_with_chat_person();
    let fx = fixture(
        "an_inactive_or_foreign_tenant_chat_binding_decides_nothing",
        Some(&org),
    );
    let state = state(&fx, &refund_action(&fx, false)).await;

    // While `acct-old`'s binding is active it decides as cora (a rejection of
    // a first proposal, so that what follows shows the revocation, not a
    // binding that never matched, is why the second decision is refused).
    bind_slack(&state, "U0CORA", ah_local_db::DEFAULT_TENANT_ID, "acct-old").await;
    let first = create(&state, refund_request(json!({ "amount_usd": 20 }))).await.unwrap();
    let rejected = reject(&state, principal("acct-old"), &first.id, Some("not now"))
        .await
        .expect("an active binding decides");
    fx.note(format_args!("rejected while bound: {rejected:?}"));
    assert_eq!(
        rejected.decision.as_ref().and_then(|d| d.person.as_deref()),
        Some("cora")
    );
    ah_bot_manager::ChatBindingStore::new(state.db.clone())
        .revoke_for_tenant("slack", "U0CORA", ah_local_db::DEFAULT_TENANT_ID)
        .await
        .expect("revoke");
    // `acct-cora`'s binding is active, but in another tenant.
    bind_slack(&state, "U0CORA", FOREIGN_TENANT, "acct-cora").await;

    let held = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let before = show(&state, &held.id).await;
    for who in ["acct-old", "acct-cora"] {
        let approved = approve(&state, principal(who), &held.id, None).await;
        fx.note(format_args!("{who} approves: {approved:?}"));
        assert!(
            matches!(approved, Err(ServerError::Forbidden(_))),
            "{who}: {approved:?}"
        );
        let rejected = reject(&state, principal(who), &held.id, Some("no")).await;
        fx.note(format_args!("{who} rejects: {rejected:?}"));
        assert!(
            matches!(rejected, Err(ServerError::Forbidden(_))),
            "{who}: {rejected:?}"
        );
    }
    let after = show(&state, &held.id).await;
    assert_eq!(
        after, before,
        "a refused decision leaves the proposal unchanged"
    );
    assert_eq!(after.status, ProposalStatus::Pending);
    assert!(after.decision.is_none());
    assert!(after.escalations.is_empty());
    assert!(fx.stub.calls().is_empty(), "nothing reached the connector");
}

/// A principal whose account maps to a person outside the chain (ian, an
/// intern) and whose chat binding maps to one inside it (cora) is decided as
/// the account's person, so the approval is refused; the grantee resolver
/// resolves the same principal to the same person.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_account_match_wins_over_a_chat_binding() {
    use ah_rest_server::grantee_resolver::{DefaultGranteeResolver, GranteeResolver};

    let org = org_with_chat_person();
    let fx = fixture("the_account_match_wins_over_a_chat_binding", Some(&org));
    let state = state(&fx, &refund_action(&fx, false)).await;
    bind_slack(&state, "U0CORA", ah_local_db::DEFAULT_TENANT_ID, "acct-ian").await;

    let held = create(&state, refund_request(json!({ "amount_usd": 150 }))).await.unwrap();
    fx.note(format_args!("held: {held:?}"));
    let refused = approve(&state, principal("acct-ian"), &held.id, None).await;
    fx.note(format_args!("refused: {refused:?}"));
    assert!(
        matches!(refused, Err(ServerError::Forbidden(_))),
        "{refused:?}"
    );
    let after = show(&state, &held.id).await;
    assert_eq!(after.status, ProposalStatus::Pending);
    assert!(after.decision.is_none());
    assert!(fx.stub.calls().is_empty());

    // The grantee resolver, over the same database and workspace, resolves the
    // principal to ian's authority, not cora's.
    let workspace_org = ah_rest_server::config::resolve_session_org_context(
        &state.db,
        ah_local_db::DEFAULT_TENANT_ID,
        Some(fx.workspace.path()),
    )
    .await
    .expect("the org resolves")
    .expect("the workspace has an org");
    let claims = Claims {
        sub: "acct-ian".to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: vec![],
        active_team_id: None,
    };
    let (_, authority) = DefaultGranteeResolver::new(state.db.clone())
        .resolve(Some(&claims), &tenant(), None, Some(fx.workspace.path()))
        .await;
    assert_eq!(authority, workspace_org.resolve("ian", None));
    assert_ne!(authority, workspace_org.resolve("cora", None));
    // Both resolve through the one identity-chain function, which names ian.
    assert_eq!(
        ah_rest_server::grantee_resolver::person_for_principal(
            &state.db,
            &workspace_org,
            "acct-ian",
            &tenant(),
        )
        .await
        .as_deref(),
        Some("ian")
    );
}

// ---------------------------------------------------------------------------
// Slice 7b: a connector call's capability is its tool capability, resolved
// through its connector and top-level sets (`specs/Department-SaaS-Connectors.md`
// § "Capability sets: families, connectors and tools"). The registry is the
// server's own, built at start from the Extension store, which serves the
// built-in `xero-accounting` (reads `read_only`) and `quickbooks-accounting`
// (reads `write_gated`), both naming `ledger.read`.
// ---------------------------------------------------------------------------

/// The connector capability of the built-in QuickBooks connector under
/// `ledger.read`.
const QUICKBOOKS_LEDGER: &str = "ledger.read.quickbooks_accounting";
/// The tool capability of a QuickBooks read.
const QUICKBOOKS_READ_CAP: &str = "ledger.read.quickbooks_accounting.quickbooks_accounts_list";
/// The tool capability of a Xero read.
const XERO_READ_CAP: &str = "ledger.read.xero_accounting.xero_invoices_list";

/// `POST /api/v1/proposals` for a QuickBooks read, which is write-gated.
fn quickbooks_read() -> CreateProposalRequest {
    CreateProposalRequest {
        extension: "quickbooks-accounting".to_string(),
        tool: "quickbooks.accounts.list".to_string(),
        arguments: json!({}),
        session_id: SESSION.to_string(),
        supporting_documents: Vec::new(),
    }
}

/// The operations' capabilities of `ledger.read` in the server's registry,
/// less those of `excluded` members: what a route write that creates the
/// entry admits.
fn ledger_reads_less(state: &AppState, excluded: &[&str]) -> Vec<String> {
    state
        .capability_registry
        .current()
        .set_operations("ledger.read")
        .into_iter()
        .filter(|op| !excluded.iter().any(|member| op.starts_with(&format!("{member}."))))
        .collect()
}

/// `GET /api/v1/sessions/{SESSION}/capability-policy`, as the owner reads it:
/// what the gateway copies.
async fn session_policy(state: &AppState) -> ah_rest_api_contract::SessionEffectivePolicy {
    ah_rest_server::handlers::capability_policy::get_session_capability_policy(
        Extension(tenant()),
        Extension(owner()),
        Extension(ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
    )
    .await
    .expect("the session's effective policy")
    .0
}

/// The row of `capability` in `tier` of a session's effective policy.
fn row<'p>(
    policy: &'p ah_rest_api_contract::SessionEffectivePolicy,
    capability: &str,
    tier: &str,
) -> &'p ah_rest_api_contract::SessionOperationEffect {
    policy
        .operations
        .iter()
        .find(|op| op.capability == capability && op.tier.as_deref() == Some(tier))
        .unwrap_or_else(|| panic!("{capability} in {tier} is in the effective policy"))
}

/// A workspace entry `"ledger.read"` that excludes QuickBooks' connector
/// decides the Xero reads and not the QuickBooks ones, in the effective
/// policy the gateway copies and on the proposal route alike:
///
/// - `unattended`: a Xero read is `unattended` by the entry (the gateway
///   forwards it); a QuickBooks read keeps the preset's `approval` and is
///   held for a person;
/// - `denied`: a Xero read is `denied`; the excluded QuickBooks read is not
///   refused but held, since the family's entry does not reach it.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_family_entry_excluding_a_connector_decides_the_others_reads_and_holds_the_excluded_ones()
{
    let fx = fixture(
        "a_family_entry_excluding_a_connector_decides_the_others_reads_and_holds_the_excluded_ones",
        Some(ORG),
    );
    for (effect, expected) in [
        ("unattended", ah_rest_api_contract::Effect::Unattended),
        ("denied", ah_rest_api_contract::Effect::Denied),
    ] {
        let state = state(&fx, &[]).await;
        seed_policy(
            &state,
            3,
            json!({ "ledger.read": {
                "effect": effect,
                "exclude": [QUICKBOOKS_LEDGER],
                "admitted": ledger_reads_less(&state, &[QUICKBOOKS_LEDGER]),
            } }),
        )
        .await;
        let policy = session_policy(&state).await;
        let xero = row(&policy, XERO_READ_CAP, "read_only");
        fx.note(format_args!("{effect}: xero {xero:?}"));
        assert_eq!(xero.effect, expected, "{effect}");
        assert_eq!(
            xero.source,
            ah_rest_api_contract::EffectSource::Entry {
                key: "ledger.read".into()
            }
        );
        let quickbooks = row(&policy, QUICKBOOKS_READ_CAP, "write_gated");
        fx.note(format_args!("{effect}: quickbooks {quickbooks:?}"));
        assert_eq!(quickbooks.effect, ah_rest_api_contract::Effect::Approval);
        assert!(
            matches!(
                quickbooks.source,
                ah_rest_api_contract::EffectSource::Preset { .. }
            ),
            "the excluded member takes the preset: {quickbooks:?}"
        );
        let held = hold(&state, quickbooks_read())
            .await
            .unwrap_or_else(|err| panic!("{effect}: the excluded read is held, got {err:?}"));
        assert_eq!(held.status, "proposal_queued", "{effect}");
        assert_eq!(held.proposal.status, ProposalStatus::Pending, "{effect}");
    }
    assert!(fx.stub.calls().is_empty(), "a held call never runs");
}

/// An entry keyed by a set decides alone only the members it admits
/// (§ "Capability sets", "How a set's entry applies", step 3): a member it
/// does not admit is never loosened by it, and always tightened. The
/// QuickBooks read is left out of `admitted`: under `"ledger.read" =
/// "unattended"` it keeps the preset's `approval` and is held, while an
/// admitted Xero read is `unattended`; under `"ledger.read" = "denied"` it is
/// refused with `403`, naming its tool capability and the key.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_member_not_admitted_is_tightened_by_its_sets_entry_and_never_loosened() {
    let fx = fixture(
        "a_member_not_admitted_is_tightened_by_its_sets_entry_and_never_loosened",
        Some(ORG),
    );
    let not_admitted = |state: &AppState| -> Vec<String> {
        ledger_reads_less(state, &[])
            .into_iter()
            .filter(|op| op != QUICKBOOKS_READ_CAP)
            .collect()
    };

    let state_loose = state(&fx, &[]).await;
    seed_policy(
        &state_loose,
        2,
        json!({ "ledger.read": { "effect": "unattended", "admitted": not_admitted(&state_loose) } }),
    )
    .await;
    let policy = session_policy(&state_loose).await;
    assert_eq!(
        row(&policy, XERO_READ_CAP, "read_only").effect,
        ah_rest_api_contract::Effect::Unattended
    );
    let quickbooks = row(&policy, QUICKBOOKS_READ_CAP, "write_gated");
    fx.note(format_args!(
        "not admitted, unattended entry: {quickbooks:?}"
    ));
    assert_eq!(
        quickbooks.effect,
        ah_rest_api_contract::Effect::Approval,
        "not loosened"
    );
    let held = hold(&state_loose, quickbooks_read()).await.expect("held");
    assert_eq!(held.status, "proposal_queued");

    let state_strict = state(&fx, &[]).await;
    seed_policy(
        &state_strict,
        4,
        json!({ "ledger.read": { "effect": "denied", "admitted": not_admitted(&state_strict) } }),
    )
    .await;
    let refused = hold(&state_strict, quickbooks_read())
        .await
        .expect_err("a member not admitted is still tightened");
    fx.note(format_args!("not admitted, denied entry: {refused:?}"));
    assert_denied(&refused, QUICKBOOKS_READ_CAP, "ledger.read", 4);
    assert!(listed(&state_strict).await.is_empty(), "nothing is held");
}

/// An organization cap keyed by a capability set caps every operation of
/// every member, whatever a member's own workspace entry says
/// (§ "Capability sets", "How this composes with the generic layer", "The
/// organization cap"): a cap `denied` on QuickBooks' connector capability
/// refuses its reads although the workspace makes both the family and the
/// tool itself `unattended`; a cap `approval` on `ledger.read` holds a Xero
/// read the workspace makes `unattended`.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_organization_cap_keyed_by_a_set_caps_a_member_with_a_looser_workspace_entry() {
    let fx = fixture(
        "an_organization_cap_keyed_by_a_set_caps_a_member_with_a_looser_workspace_entry",
        Some(ORG),
    );
    let state = state(&fx, &[]).await;
    seed_policy(
        &state,
        5,
        json!({
            "ledger.read": { "effect": "unattended", "admitted": ledger_reads_less(&state, &[]) },
            QUICKBOOKS_READ_CAP: { "effect": "unattended" },
            XERO_READ_CAP: { "effect": "unattended" },
        }),
    )
    .await;
    seed_org_cap(
        &state,
        json!({
            QUICKBOOKS_LEDGER: { "effect": "denied" },
            "ledger.read": { "effect": "approval" },
        }),
    )
    .await;
    let refused = hold(&state, quickbooks_read())
        .await
        .expect_err("the cap on the connector capability denies it");
    fx.note(format_args!("capped: {refused:?}"));
    assert_denied(&refused, QUICKBOOKS_READ_CAP, QUICKBOOKS_LEDGER, 5);
    assert!(listed(&state).await.is_empty());

    let policy = session_policy(&state).await;
    let xero = row(&policy, XERO_READ_CAP, "read_only");
    fx.note(format_args!("xero under the family cap: {xero:?}"));
    assert_eq!(xero.effect, ah_rest_api_contract::Effect::Approval);
    assert_eq!(
        xero.source,
        ah_rest_api_contract::EffectSource::Cap {
            layer: "org".into(),
            key: "ledger.read".into()
        }
    );
}

/// The re-check before a person's approval resolves the call's own tool
/// capability: a QuickBooks read held while `"ledger.read"` needed approval,
/// whose connector the entry then excludes, is re-judged under its own
/// resolution, which a `family:ledger` shorthand makes `denied`. The
/// approval does not take effect: the decider is answered `403` naming the
/// tool capability and the key, the proposal is rejected by the policy
/// (APR-AREQ10), and the connector is never called.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_member_excluded_after_its_call_was_held_is_rejudged_under_its_own_resolution() {
    let fx = fixture(
        "a_member_excluded_after_its_call_was_held_is_rejudged_under_its_own_resolution",
        None,
    );
    let state = state(&fx, &[]).await;
    seed_policy(
        &state,
        1,
        json!({ "ledger.read": { "effect": "approval" } }),
    )
    .await;
    let pending = create(&state, quickbooks_read()).await.expect("held under approval");
    change_policy(
        &state,
        2,
        json!({
            "ledger.read": { "effect": "approval", "exclude": [QUICKBOOKS_LEDGER] },
            "family:ledger": { "effect": "denied" },
        }),
    )
    .await;
    let refused = approve(&state, owner(), &pending.id, None)
        .await
        .expect_err("the excluded member is denied by the shorthand");
    fx.note(format_args!("decision: {refused:?}"));
    assert_denied(&refused, QUICKBOOKS_READ_CAP, "family:ledger", 2);
    assert_rejected_by_policy(&show(&state, &pending.id).await, 2);
    assert!(fx.stub.calls().is_empty(), "the connector was never called");
}

/// The workspace policy record of the tenant default, as stored.
async fn stored_policy(state: &AppState) -> CapabilityPolicyDocument {
    ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant())
        .list(&ah_local_db::LoginRequestFilter {
            kind: Some(ah_local_db::RequestKind::CapabilityPolicy),
            ..Default::default()
        })
        .await
        .expect("the policy records")
        .into_iter()
        .filter_map(|row| row.approval)
        .filter_map(|value| serde_json::from_value::<CapabilityPolicyDocument>(value).ok())
        .find(|document| document.scope == PolicyScope::Workspace && document.workspace.is_none())
        .expect("the workspace policy")
}

/// The one-time upgrade fill (§ "Capability sets", "Entries written before
/// `admitted` existed", open question 18 option (a)). A policy stored before
/// capability sets, with an entry keyed by a set and no `admitted`:
///
/// - the first start fills it with the set's operations' capabilities, in
///   one new revision with one `policy_changed` audit entry that names no
///   person and lists what it admitted, and marks the policy; the entry
///   keeps deciding what it decided before (a QuickBooks read stays
///   `unattended` under `"ledger.read" = "unattended"`); a shorthand entry is
///   no set and is left as it was;
/// - a restart fills nothing and audits nothing;
/// - an entry written after the fill without `admitted` is never filled by a
///   later start.
///
/// Each start is a server over the same database file, as a restart is.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_upgrade_fill_runs_once_at_start_and_never_refills_a_later_entry() {
    let fx = fixture(
        "the_upgrade_fill_runs_once_at_start_and_never_refills_a_later_entry",
        None,
    );
    let before_upgrade = file_backed_state(&fx, &[]).await;
    let legacy = CapabilityPolicyDocument {
        scope: PolicyScope::Workspace,
        workspace: None,
        revision: 4,
        policy: CapabilityPolicyBody {
            effects: serde_json::from_value(json!({
                "ledger.read": { "effect": "unattended" },
                "family:cms": { "effect": "approval" },
            }))
            .expect("entries"),
            ..Default::default()
        },
        uses: Default::default(),
        audit: Vec::new(),
        admitted_upgraded: false,
    };
    ah_local_db::LoginRequestStore::new(before_upgrade.db.as_ref(), &tenant())
        .create_approval(&ah_local_db::CreateApprovalRequestParams {
            kind: ah_local_db::RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some("operator".to_string()),
            approval: serde_json::to_value(&legacy).expect("a policy document"),
            expires_at: None,
        })
        .await
        .expect("the legacy policy record");

    let upgraded = file_backed_state(&fx, &[]).await;
    let document = stored_policy(&upgraded).await;
    fx.note(format_args!("after the first start: {document:#?}"));
    assert!(document.admitted_upgraded);
    assert_eq!(document.revision, 5);
    let reads: Vec<String> = upgraded
        .capability_registry
        .current()
        .set_operations("ledger.read")
        .into_iter()
        .collect();
    assert!(reads.iter().any(|op| op == QUICKBOOKS_READ_CAP));
    assert_eq!(document.policy.effects["ledger.read"].admitted, Some(reads));
    assert_eq!(document.policy.effects["family:cms"].admitted, None);
    assert_eq!(document.audit.len(), 1, "{:?}", document.audit);
    let audit = &document.audit[0];
    assert_eq!(
        audit.event,
        ah_rest_api_contract::ApprovalAuditEvent::PolicyChanged
    );
    assert_eq!(audit.actor, None, "no person made the change");
    assert_eq!(
        audit.actor_kind,
        ah_rest_api_contract::ApprovalActorKind::System
    );
    let detail = audit.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("ledger.read") && detail.contains(QUICKBOOKS_READ_CAP),
        "{detail}"
    );
    let change = audit.policy_change.as_ref().expect("the change");
    assert_eq!((change.revision_before, change.revision_after), (4, 5));
    assert_eq!(
        change.entries.iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>(),
        ["ledger.read"]
    );
    assert_eq!(
        row(
            &session_policy(&upgraded).await,
            QUICKBOOKS_READ_CAP,
            "write_gated"
        )
        .effect,
        ah_rest_api_contract::Effect::Unattended,
        "the entry keeps deciding what it decided before"
    );

    let restarted = file_backed_state(&fx, &[]).await;
    let again = stored_policy(&restarted).await;
    assert_eq!(again.revision, 5, "a restart fills nothing");
    assert_eq!(again.audit.len(), 1, "a restart audits nothing");

    // An entry written after the fill, without `admitted`: kept so.
    change_policy(
        &restarted,
        6,
        json!({ "ledger.read": { "effect": "unattended" } }),
    )
    .await;
    let later = file_backed_state(&fx, &[]).await;
    let document = stored_policy(&later).await;
    assert_eq!(document.revision, 6);
    assert_eq!(document.policy.effects["ledger.read"].admitted, None);
    assert_eq!(document.audit.len(), 1);
    assert_ne!(
        row(
            &session_policy(&later).await,
            QUICKBOOKS_READ_CAP,
            "write_gated"
        )
        .effect,
        ah_rest_api_contract::Effect::Unattended,
        "an entry nobody admitted for does not loosen"
    );
}

/// Store `document` as a policy record of the default tenant, through the
/// store, as a server before capability sets left it when it is unmarked.
async fn store_document(state: &AppState, document: &CapabilityPolicyDocument) {
    ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant())
        .create_approval(&ah_local_db::CreateApprovalRequestParams {
            kind: ah_local_db::RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some("operator".to_string()),
            approval: serde_json::to_value(document).expect("a policy document"),
            expires_at: None,
        })
        .await
        .expect("the policy record");
}

/// The upgrade fill a start runs, over this server's database and registry.
async fn upgrade_now(
    state: &AppState,
) -> ah_rest_server::handlers::capability_policy::AdmittedUpgrade {
    ah_rest_server::handlers::capability_policy::upgrade_admitted_at_start(
        state.db.as_ref(),
        &state.capability_registry.current(),
    )
    .await
    .expect("the scan runs")
}

/// A workspace policy of the tenant default at `revision` with `entries`,
/// written before capability sets (no upgrade marker).
fn legacy_policy(revision: u64, entries: Value) -> CapabilityPolicyDocument {
    CapabilityPolicyDocument {
        scope: PolicyScope::Workspace,
        workspace: None,
        revision,
        policy: CapabilityPolicyBody {
            effects: serde_json::from_value(entries).expect("entries"),
            ..Default::default()
        },
        uses: Default::default(),
        audit: Vec::new(),
        admitted_upgraded: false,
    }
}

/// The served registry follows the Extension store
/// (`specs/Department-SaaS-Connectors.md` § "Capability sets", "How the
/// sets are derived": "again whenever the store changes, before it serves a
/// call of a changed connector"). A connector installed after the server
/// started has its calls judged, not refused: its write is held under the
/// policy and its tool capabilities are in the session's effective policy.
/// Once it is removed, its tool capabilities leave the effective policy, the
/// entries that name it are kept in the policy and match nothing, and the
/// session's policy still reads.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_connector_installed_after_start_is_judged_and_one_removed_keeps_its_entries() {
    let fx = fixture(
        "a_connector_installed_after_start_is_judged_and_one_removed_keeps_its_entries",
        Some(ORG),
    );
    let state = state(&fx, &[]).await;
    let reply_cap = "docs.suggest.docs_suggest.gdocs_comments_reply";
    assert!(state.capability_registry.current().get(reply_cap).is_none());
    install(&fx, "docs-suggest", DOCS_SUGGEST_TOML);

    let reply = || CreateProposalRequest {
        extension: "docs-suggest".to_string(),
        tool: "gdocs.comments.reply".to_string(),
        arguments: json!({ "document_id": "doc-1", "folder_id": "marketing", "text": "r" }),
        session_id: SESSION.to_string(),
        supporting_documents: Vec::new(),
    };
    let held = hold(&state, reply())
        .await
        .expect("the newly installed connector's write is judged and held");
    assert_eq!(held.status, "proposal_queued");
    let policy = session_policy(&state).await;
    assert_eq!(
        row(&policy, reply_cap, "write_gated").effect,
        ah_rest_api_contract::Effect::Approval
    );

    // An entry naming the connector, then the connector removed.
    seed_policy(
        &state,
        2,
        json!({ "docs.suggest.docs_suggest": { "effect": "denied" } }),
    )
    .await;
    std::fs::remove_dir_all(fx._home.path().join("extensions").join("docs-suggest")).unwrap();
    let policy = session_policy(&state).await;
    fx.note(format_args!(
        "after removal: {} operations",
        policy.operations.len()
    ));
    assert!(
        !policy
            .operations
            .iter()
            .any(|op| op.capability.starts_with("docs.suggest.docs_suggest")),
        "its operations left the effective policy"
    );
    assert!(state.capability_registry.current().get(reply_cap).is_none());
    assert!(
        stored_policy(&state)
            .await
            .policy
            .effects
            .contains_key("docs.suggest.docs_suggest"),
        "the entry naming it is kept"
    );
}

/// An operation whose capability the server's registry does not hold is
/// refused with `422`, not resolved: here a registry that does not follow
/// the store and holds the step capabilities alone, as a connector changed
/// between the rebuild and the read of its rule would leave it.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_call_whose_capability_the_registry_does_not_hold_is_refused_with_422() {
    let fx = fixture(
        "a_call_whose_capability_the_registry_does_not_hold_is_refused_with_422",
        Some(ORG),
    );
    let mut state = state(&fx, &[]).await;
    state.capability_registry = std::sync::Arc::new(
        ah_rest_server::handlers::connector_catalog::ServedCapabilityRegistry::fixed(
            ah_rest_api_contract::CapabilityRegistry::steps(),
        ),
    );
    let refused = hold(
        &state,
        refund_request(json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect_err("the capability is not in the registry");
    fx.note(format_args!("{refused:?}"));
    assert!(
        matches!(refused, ServerError::UnprocessableEntity(ref message) if message.contains(REFUND_CAP)),
        "{refused:?}"
    );
    assert!(listed(&state).await.is_empty(), "nothing is held");
}

/// The upgrade fill goes on past a policy it cannot upgrade: a record of an
/// organization whose id is not a tenant id is counted as failed and left,
/// and the tenant's own legacy policy after it is still filled and marked.
/// The bad record is written with SQL, since no store writes such an id.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_upgrade_fill_goes_on_past_a_policy_it_cannot_upgrade() {
    let fx = fixture(
        "the_upgrade_fill_goes_on_past_a_policy_it_cannot_upgrade",
        None,
    );
    let state = state(&fx, &[]).await;
    let legacy = legacy_policy(4, json!({ "ledger.read": { "effect": "unattended" } }));
    // Sorted before every tenant id, so the scan meets it first.
    sqlx::query(
        "INSERT INTO login_requests (org_id, provider, status, profile_path, kind, approval) \
         VALUES ('!not-a-tenant', 'approval', 'pending', '', 'capability_policy', ?)",
    )
    .bind(serde_json::to_string(&legacy).expect("a document"))
    .execute(state.db.pool())
    .await
    .expect("the unreadable organization's record");
    store_document(&state, &legacy).await;

    let report = upgrade_now(&state).await;
    fx.note(format_args!("{report:?}"));
    assert_eq!(report.filled, 1);
    assert_eq!(report.failed, 1);
    let document = stored_policy(&state).await;
    assert!(document.admitted_upgraded);
    assert_eq!(document.revision, 5);
    assert!(document.policy.effects["ledger.read"].admitted.is_some());
}

/// A policy with nothing to fill gets the marker alone: no new revision and
/// no audit entry. An entry without `admitted` written after that is not
/// filled by a later start.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_policy_with_nothing_to_fill_is_marked_alone_and_never_filled_later() {
    let fx = fixture(
        "a_policy_with_nothing_to_fill_is_marked_alone_and_never_filled_later",
        None,
    );
    let state = state(&fx, &[]).await;
    store_document(
        &state,
        &legacy_policy(2, json!({ "family:cms": { "effect": "approval" } })),
    )
    .await;
    let report = upgrade_now(&state).await;
    assert_eq!((report.filled, report.failed), (0, 0));
    let document = stored_policy(&state).await;
    assert!(document.admitted_upgraded, "marked");
    assert_eq!(document.revision, 2, "no new revision");
    assert!(document.audit.is_empty(), "nothing audited");

    change_policy(
        &state,
        3,
        json!({ "ledger.read": { "effect": "unattended" } }),
    )
    .await;
    let report = upgrade_now(&state).await;
    assert_eq!(report.filled, 0);
    let document = stored_policy(&state).await;
    assert_eq!(document.revision, 3);
    assert_eq!(document.policy.effects["ledger.read"].admitted, None);
}
