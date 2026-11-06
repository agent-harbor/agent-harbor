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
//! production org resolver), the proposal ledger and artifacts on a real
//! filesystem, and the shared operation executor's HTTP effect path.
//!
//! What is a test double, and why:
//!
//! - **The external connector is a local stub MCP server** ([`StubMcpServer`]):
//!   the claims under test are about the connector's side of the boundary (a
//!   held call never reaches it, an approved one reaches it exactly once under
//!   the proposal id as idempotency key, a lost answer is recovered only as the
//!   registration allows), and only a listener that records what arrives can
//!   show that. It honours `Idempotency-Key` as a receiver that offers one does.
//! - **The notification router is a recorder**, as in the moderated-driving
//!   tests: the notification store and its sinks are another subsystem's; the
//!   claim here is that the right `DraftApproval` notices are handed to the
//!   router the server publishes through.

use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_extensions::test_support::{CMS_PUBLISHER_TOML, STRIPE_FINANCE_TOML, StubMcpServer};
use ah_notification_routing::{
    NewNotification, Notification, NotificationKind, NotificationRecipient, NotificationRouter,
    NotificationState, ResolvedNotification, RouterError,
};
use ah_rest_api_contract::{
    CreateProposalRequest, DecideProposalRequest, Proposal, ProposalStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::error::ServerError;
use ah_rest_server::handlers::proposals::{
    APPROVER_HEADER, ProposalListQuery, approve_proposal, create_proposal, get_proposal,
    list_proposals, load_or_create_approver_token, reject_proposal,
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
    _home: tempfile::TempDir,
    _guard: HomeGuard,
    workspace: tempfile::TempDir,
    ledger: tempfile::TempDir,
    stub: StubMcpServer,
    router: Arc<RecordingRouter>,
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
/// when `org` is given), a ledger directory and a stub connector.
fn fixture(org: Option<&str>) -> Fixture {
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
    Fixture {
        _home: home,
        _guard: HomeGuard(previous),
        workspace,
        ledger: tempfile::tempdir().unwrap(),
        stub: StubMcpServer::start(),
        router: Arc::new(RecordingRouter::default()),
    }
}

async fn state(fx: &Fixture, actions: &[(&str, RegisteredIntegrationAction)]) -> AppState {
    let mut config = ServerConfig {
        database_path: ":memory:".to_string(),
        connector_proposals_dir: Some(fx.ledger.path().join("proposals")),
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

fn refund_request(fx: &Fixture, arguments: Value) -> CreateProposalRequest {
    CreateProposalRequest {
        extension: "stripe-finance".to_string(),
        tool: "stripe.refunds.create".to_string(),
        arguments,
        workspace_path: fx.workspace.path().to_string_lossy().to_string(),
        session_id: Some("session-1".to_string()),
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
/// credential from the ledger directory (which a sandboxed agent cannot read).
fn owner_headers(state: &AppState) -> HeaderMap {
    let dir = state.config.connector_proposals_dir.clone().expect("a ledger dir");
    let token = load_or_create_approver_token(&dir).expect("approver credential");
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
    get_proposal(State(state.clone()), Path(id.to_string())).await.expect("get").0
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
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, false)).await;

    let held = create(
        &state,
        refund_request(&fx, json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("held");
    assert_eq!(held.status, ProposalStatus::Pending);
    assert_eq!(held.execution.state, "not_started");
    assert!(
        fx.stub.calls().is_empty(),
        "a write-gated call is never executed when held"
    );
    let before = artifact_text(&fx, &held);
    assert!(before.contains("\"charge\": \"ch_1\""), "{before}");

    let done = approve(&state, owner(), &held.id, Some("looks right")).await.expect("approved");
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
    let second = create(&state, refund_request(&fx, json!({ "amount_usd": 20 }))).await.unwrap();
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
/// sandbox-hidden ledger directory. Without it (none, a wrong one, one for
/// another ledger) neither approve nor reject works, nothing runs, and the
/// proposal stays pending; with it the decision goes through.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_unauthenticated_caller_without_the_approver_credential_cannot_decide() {
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(
        &state,
        refund_request(&fx, json!({ "amount_usd": 150, "charge": "ch_1" })),
    )
    .await
    .expect("held");

    let wrong = {
        let mut headers = HeaderMap::new();
        headers.insert(APPROVER_HEADER, "not-the-credential".parse().unwrap());
        headers
    };
    let other_ledger = tempfile::tempdir().unwrap();
    let foreign = {
        let token = load_or_create_approver_token(other_ledger.path()).unwrap();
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

    // The credential is the ledger's own, owner-only on disk.
    let ledger_dir = state.config.connector_proposals_dir.clone().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(ledger_dir.join("approver.token"))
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
    assert_eq!(done.status, ProposalStatus::Approved);
    assert_eq!(fx.stub.calls().len(), 1);
}

/// A restricted org: only the chain or a grant holder decides, approving over
/// the caller's spend envelope is refused and escalated (never approved), and
/// the right `DraftApproval` notices reach the router.
#[tokio::test]
#[serial_test::serial(env)]
async fn only_the_chain_may_approve_and_an_over_envelope_spend_escalates() {
    let fx = fixture(Some(ORG));
    let state = state(&fx, &refund_action(&fx, false)).await;

    // $150 is within the finance lead's $200: routed to ana by account.
    let small = create(&state, refund_request(&fx, json!({ "amount_usd": 150 }))).await.unwrap();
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
    assert_eq!(done.execution.state, "executed");
    assert_eq!(
        done.decision.as_ref().unwrap().person.as_deref(),
        Some("ana")
    );
    assert_eq!(fx.stub.effect_count(), 1);

    // $5000 is routed past ana's envelope straight to the founder level...
    let before = fx.router.all().len();
    let large = create(&state, refund_request(&fx, json!({ "amount_usd": 5000 })))
        .await
        .unwrap();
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
    let _ = approve(&state, principal("acct-ana"), &large.id, None).await;
    assert_eq!(show(&state, &large.id).await.escalations.len(), 1);

    // The founder approves it.
    let done = approve(&state, principal("acct-zed"), &large.id, Some("approved"))
        .await
        .expect("zed approves");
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
            workspace_path: fx.workspace.path().to_string_lossy().to_string(),
            session_id: None,
            supporting_documents: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(post.approval_category, "publication.approve");
    assert_eq!(post.routing.chain, ["marketing_lead", "founder"]);
    assert!(post.artifact_path.starts_with("departments/marketing/outbox/posts/"));
    // Marketing's lead may not approve a spend; the founder (wildcard) may decide anything.
    let refund = create(&state, refund_request(&fx, json!({ "amount_usd": 10 }))).await.unwrap();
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
    let fx = fixture(Some(ORG));
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state, refund_request(&fx, json!({ "amount_usd": 150 }))).await.unwrap();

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

/// The ledger, not the workspace artifact, decides what runs: an agent that
/// rewrites its pending proposal's payload after the fact changes nothing.
#[tokio::test]
#[serial_test::serial(env)]
async fn editing_the_artifact_does_not_change_what_an_approval_runs() {
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, false)).await;
    let held = create(&state, refund_request(&fx, json!({ "amount_usd": 10 }))).await.unwrap();
    let path = fx.workspace.path().join(&held.artifact_path);
    let forged = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"amount_usd\": 10", "\"amount_usd\": 99999");
    std::fs::write(&path, forged).unwrap();

    let done = approve(&state, owner(), &held.id, None).await.expect("approved");
    assert_eq!(done.execution.state, "executed");
    assert_eq!(fx.stub.calls()[0].arguments, json!({ "amount_usd": 10 }));
    // The tampered file is not the proposal's artifact any longer only if its
    // marker was removed; here it still is, so the receipt is appended to it.
    assert!(std::fs::read_to_string(&path).unwrap().contains("## Execution receipt"));

    // An artifact replaced by something else is left alone; the effect still stands.
    let second = create(&state, refund_request(&fx, json!({ "amount_usd": 11 }))).await.unwrap();
    let second_path = fx.workspace.path().join(&second.artifact_path);
    std::fs::write(&second_path, "# not the proposal\n").unwrap();
    let done = approve(&state, owner(), &second.id, None).await.expect("approved");
    assert_eq!(done.execution.state, "executed");
    assert_eq!(
        std::fs::read_to_string(&second_path).unwrap(),
        "# not the proposal\n"
    );
    assert_eq!(fx.stub.effect_count(), 2);
}

/// An approval with no integration action registered for the tool is refused
/// before anything is claimed, so it can be approved once the operator registers one.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_approval_with_nothing_registered_to_run_it_is_refused_unclaimed() {
    let fx = fixture(None);
    let unregistered = state(&fx, &[]).await;
    let held = create(
        &unregistered,
        refund_request(&fx, json!({ "amount_usd": 10 })),
    )
    .await
    .unwrap();
    let refusal = approve(&unregistered, owner(), &held.id, None)
        .await
        .expect_err("nothing registered");
    assert!(
        matches!(&refusal, ServerError::UnprocessableEntity(m) if m.contains("stripe.refunds.create")),
        "{refusal:?}"
    );
    assert_eq!(
        show(&unregistered, &held.id).await.status,
        ProposalStatus::Pending
    );

    // The operator registers the action; the same proposal then runs, once.
    let registered = state(&fx, &refund_action(&fx, false)).await;
    let done = approve(&registered, owner(), &held.id, None).await.expect("approved");
    assert_eq!(done.execution.state, "executed");
    assert_eq!(fx.stub.effect_count(), 1);
}

/// A connector that answers with a refusal is a failed effect: recorded with
/// its receipt, never retried, and a replay is refused.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_connector_refusal_is_a_failed_effect_and_is_not_retried() {
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, true)).await;
    fx.stub.answer_with_status(500);
    let held = create(&state, refund_request(&fx, json!({ "amount_usd": 10 }))).await.unwrap();
    let done = approve(&state, owner(), &held.id, None).await.expect("decision recorded");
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
    let fx = fixture(None);
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let down = vec![(
        "stripe.refunds.create",
        action_for(&format!("http://127.0.0.1:{port}/mcp"), false),
    )];
    let broken = state(&fx, &down).await;
    let held = create(&broken, refund_request(&fx, json!({ "amount_usd": 10 }))).await.unwrap();
    let first = approve(&broken, owner(), &held.id, None).await.expect("decision recorded");
    assert_eq!(first.execution.state, "failed");
    assert_eq!(first.execution.retryable, Some(true));
    assert_eq!(
        first.execution.receipt.as_ref().unwrap().outcome,
        "dispatch_failed"
    );
    assert!(fx.stub.calls().is_empty());

    let healthy = state(&fx, &refund_action(&fx, false)).await;
    let again = approve(&healthy, owner(), &held.id, None).await.expect("retried");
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
    let fx = fixture(None);
    let state_idempotent = state(&fx, &refund_action(&fx, true)).await;
    let held = create(
        &state_idempotent,
        refund_request(&fx, json!({ "amount_usd": 10 })),
    )
    .await
    .unwrap();
    fx.stub.lose_next_answers(1);
    let done = approve(&state_idempotent, owner(), &held.id, None).await.expect("approved");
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
    let fx = fixture(None);
    let state_plain = state(&fx, &refund_action(&fx, false)).await;
    let held = create(
        &state_plain,
        refund_request(&fx, json!({ "amount_usd": 10 })),
    )
    .await
    .unwrap();
    fx.stub.lose_next_answers(1);
    let done = approve(&state_plain, owner(), &held.id, None).await.expect("decision recorded");
    assert_eq!(done.execution.state, "ambiguous", "{done:?}");
    assert!(done.execution.reason.is_some());
    assert_eq!(fx.stub.calls().len(), 1);
    assert_eq!(fx.stub.effect_count(), 1);
    // Approving again (resuming) must not send: it could do the effect twice.
    let again = approve(&state_plain, owner(), &held.id, None).await.expect("resumed");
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
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, false)).await;
    let try_create = |extension: &str, tool: &str, arguments: Value, workspace: &FsPath| {
        let request = CreateProposalRequest {
            extension: extension.to_string(),
            tool: tool.to_string(),
            arguments,
            workspace_path: workspace.to_string_lossy().to_string(),
            session_id: None,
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
        let err = try_create("stripe-finance", tool, json!({}), ws).await.expect_err(tool);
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
        let err = try_create("stripe-finance", "stripe.refunds.create", arguments, ws)
            .await
            .expect_err("amount");
        assert!(matches!(err, ServerError::BadRequest(_)), "{err:?}");
    }
    // Unknown connector, a name that is not a slug, a relative workspace.
    assert!(matches!(
        try_create("no-such-connector", "x.y", json!({}), ws).await,
        Err(ServerError::NotFound(_))
    ));
    assert!(matches!(
        try_create("../stripe-finance", "x.y", json!({}), ws).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        try_create(
            "stripe-finance",
            "stripe.refunds.create",
            json!({ "amount_usd": 1 }),
            FsPath::new("relative/dir")
        )
        .await,
        Err(ServerError::BadRequest(_))
    ));
    // Nothing was written or recorded by any of them.
    assert!(!ws.join("departments").exists());
    let listed = list_proposals(State(state.clone()), Query(ProposalListQuery::default()))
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
    let fx = fixture(None);
    let state = state(&fx, &refund_action(&fx, false)).await;
    let refund = create(&state, refund_request(&fx, json!({ "amount_usd": 5 }))).await.unwrap();
    let post = create(
        &state,
        CreateProposalRequest {
            extension: "cms-publisher".to_string(),
            tool: "cms.publish_post".to_string(),
            arguments: json!({}),
            workspace_path: fx.workspace.path().to_string_lossy().to_string(),
            session_id: None,
            supporting_documents: vec![],
        },
    )
    .await
    .unwrap();
    approve(&state, owner(), &refund.id, None).await.unwrap();

    let list = |department: Option<&str>, status: Option<&str>| {
        let state = state.clone();
        let query = ProposalListQuery {
            department: department.map(str::to_string),
            status: status.map(str::to_string),
        };
        async move { list_proposals(State(state), Query(query)).await }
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
        get_proposal(State(state.clone()), Path("../../etc/passwd".to_string())).await,
        Err(ServerError::BadRequest(_))
    ));
    assert!(matches!(
        get_proposal(
            State(state.clone()),
            Path("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B".to_string())
        )
        .await,
        Err(ServerError::NotFound(_))
    ));

    let mut multi = state.clone();
    multi.config.deployment_mode = ah_rest_server::config::DeploymentMode::MultiTenant;
    assert!(matches!(
        list_proposals(State(multi.clone()), Query(ProposalListQuery::default())).await,
        Err(ServerError::NotFound(_))
    ));
    assert!(matches!(
        create(&multi, refund_request(&fx, json!({ "amount_usd": 1 }))).await,
        Err(ServerError::NotFound(_))
    ));
}
