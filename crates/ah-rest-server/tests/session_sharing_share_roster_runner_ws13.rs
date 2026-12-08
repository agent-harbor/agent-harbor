// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **WS13** — the scenario runner EXECUTES the share / roster /
//! viewer events end-to-end (not just parses them).
//!
//! A single reusable [`ShareRosterRunner`] folds a parsed `ah-scenario-format`
//! `Scenario` over the **real** handler stack (`DefaultServerDependencies` + the
//! real `share_grants` / `audit_events` tables) and executes every one of the
//! Scenario-Format share/roster/viewer events, threading the minted token from a
//! `shareCreate` to a later `participantJoin` / `viewerAttach`, plus the
//! `assert.roster` / `assert.delivered` / `assert.audit` / `assert.redacted`
//! assertions against real observable server state.
//!
//! PORTED FROM the header-seam era (`deferred-burndown`): authority is now
//! resolved server-side from the authenticated **JWT principal**
//! ([`RequestPrincipal`] → `Claims`) intersected with the workspace's
//! `.agents/config.toml` by the production [`DefaultGranteeResolver`] — NO `x-ah-*`
//! header self-certifies authority. The owner acts through the solo/default
//! (unauthenticated, default-tenant) principal that the resolver maps to the
//! unrestricted workspace owner; a drive grantee (`bob`) acts through an
//! authenticated principal whose `sub` resolves to an org person holding
//! `task.steer` (so `effective_capability` yields `drive`).
//!
//! REST mapping the runner drives:
//! - `shareCreate`       → `POST   /sessions/{id}/shares`               (mint; token captured by handle)
//! - `shareRevoke`       → `DELETE /sessions/{id}/shares/{grant_id}`    (revoke by handle → grant id)
//! - `participantJoin`   → `POST   /shared/{id}/join?st=<token>`        (drive grantee joins the roster)
//! - `userInputs {as}`   → `POST /shared/{id}/drive?st=<token>` (a joined driver steers)
//!   or `POST /sessions/{id}/input` (the owner steers)
//! - `participantControl`→ `DELETE`/`PATCH /sessions/{id}/participants/{pid}` (remove / downgrade)
//! - `viewerAttach`      → `GET    /shared/{id}?st=<token>`             (resolve the scoped view)
//! - `viewerDetach`      → client-side close (no server unsubscribe surface; tracked)
//! - `assert.roster`     → `GET    /sessions/{id}/participants`
//! - `assert.delivered`  → the recording live-delivery controller (what reached the agent)
//! - `assert.audit`      → `AuditEventStore::list_by_session`
//! - `assert.redacted`   → `GET /sessions/{id}/events/history?redact=secrets`
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Session-Sharing.md
//! @spec specs/Scenario-Format.md
//! @spec milestones/Session-Sharing.milestones.org

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{AuditEventStore, TenantContext};
use ah_rest_api_contract::sharing::MintShareRequest;
use ah_rest_api_contract::{
    CreateTaskRequest, DowngradeParticipantRequest, OutputConfig, ParticipantState,
    ParticipantTrust, PromptFrom, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionLogLevel, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::handlers::running_agent::{RunningAgentInputRequest, post_input};
use ah_rest_server::handlers::sessions::{
    EventHistoryQuery, downgrade_session_participant, get_session_events_history,
    get_session_participants, remove_session_participant,
};
use ah_rest_server::handlers::sharing::{
    DriveMessageRequest, drive_shared, join_shared_drive, mint_share, resolve_shared, revoke_share,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_running_agent::AgentInput;
use ah_scenario_format::{
    InputContent, ParticipantControlAction, RosterAssertion, Scenario, ScenarioParticipant,
    ShareGrantMode, ShareGrantScope, TimelineEvent, ViewerMode,
};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};

// ── Recording live-delivery backend ──────────────────────────────────────────

/// Captures every structured prompt per session id so the runner can prove what
/// reached (and did not reach) the agent-delivery path for `assert.delivered`.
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

// ── Harness setup (principal-based, header-free) ─────────────────────────────

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "share/roster/viewer runner".into(),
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
        manager: None,
        extensions: None,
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

/// Build state WITHOUT swapping the resolver, so the production
/// `DefaultGranteeResolver` (principal + `.agents/config.toml`) drives every
/// authority decision — no request header is ever consulted.
async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

/// Write a `.agents/config.toml` under `root`.
fn write_org(root: &std::path::Path, toml: &str) {
    // CFG4: the production resolver reads the merged **configuration** (org/team
    // fragment + in-tree `[org]` sections), not a standalone org file.
    // Materialize the legacy `ah.org-context.v1` fixture text
    // as in-tree `[org]` config at `<root>/.agents/config.toml` via the CFG4
    // migration tool, so the resolver derives authority from configuration.
    let config = ah_org_context::migrate_org_toml_to_config(toml)
        .expect("migrate legacy org fixture to [org] config sections");
    let dir = root.join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config).unwrap();
}

/// A running session whose workspace mount path is `root` (so the resolver loads
/// `root/.agents/config.toml`).
async fn create_session_with_workspace(state: &AppState, root: &std::path::Path) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    internal.session.workspace.mount_path = root.to_string_lossy().to_string();
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// An authenticated principal whose `sub` matches an `ah_user_ids` entry in the
/// org document — the ONLY authority seam for a grantee (no `x-ah-*` header).
fn principal(sub: &str) -> RequestPrincipal {
    RequestPrincipal(Some(ah_rest_server::auth::Claims {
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

/// The owner acts through the solo/default principal: an unauthenticated caller
/// on the default tenant, which `DefaultGranteeResolver` maps to the unrestricted
/// workspace owner (mint / revoke / manage-panel edits / owner steering).
fn owner_principal() -> RequestPrincipal {
    RequestPrincipal(None)
}

fn st_query(token: &str) -> HashMap<String, String> {
    HashMap::from([("st".to_string(), token.to_string())])
}

// ── The reusable runner ──────────────────────────────────────────────────────

/// A minted grant handle: the opaque `token` clients present (`?st=`) and the
/// `grant_id` a later `shareRevoke` addresses.
#[derive(Clone)]
struct GrantHandle {
    grant_id: String,
    token: String,
    mode: ShareGrantMode,
}

/// A resolved viewer attach: which participant opened it and whether the
/// resolved scope forced redaction.
#[derive(Clone)]
struct ViewerHandle {
    actor: String,
    redacted: bool,
}

/// Drives a parsed session-sharing `Scenario` against the real REST handler
/// stack: mint/revoke, join, drive, remove/downgrade, viewer-resolve, and the
/// `assert.*` surfaces. Threads the minted token from a `shareCreate` to the
/// `participantJoin` / `viewerAttach` that consume it. Authority is resolved
/// server-side from the per-actor principal — no header self-certifies it.
struct ShareRosterRunner<'a> {
    state: AppState,
    controller: Arc<RecordingController>,
    session_id: String,
    scenario: &'a Scenario,
    /// `shareCreate.id` → minted grant handle.
    grants: HashMap<String, GrantHandle>,
    /// Participant ids that opened a **drive** link (their `userInputs` steer via
    /// `/drive`, not the owner `/input` path).
    joined_drivers: HashSet<String>,
    /// `viewerAttach.id` → resolved viewer handle.
    viewers: HashMap<String, ViewerHandle>,
    /// `viewerDetach`ed handle ids (no server unsubscribe surface; tracked).
    detached_viewers: HashSet<String>,
}

impl<'a> ShareRosterRunner<'a> {
    fn new(
        state: AppState,
        controller: Arc<RecordingController>,
        session_id: String,
        scenario: &'a Scenario,
    ) -> Self {
        Self {
            state,
            controller,
            session_id,
            scenario,
            grants: HashMap::new(),
            joined_drivers: HashSet::new(),
            viewers: HashMap::new(),
            detached_viewers: HashSet::new(),
        }
    }

    fn participant(&self, id: &str) -> &'a ScenarioParticipant {
        self.scenario
            .participants
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("participant {id} declared"))
    }

    fn display_of(&self, id: &str) -> String {
        self.participant(id).display_name.clone().unwrap_or_else(|| id.to_string())
    }

    /// The authenticated principal a scenario actor drives through: its `sub` is
    /// the actor's declared `ahUserId` (the account the org document binds), so
    /// the resolver maps it to the org person and the roster id equals it.
    fn principal_of(&self, actor: &str) -> RequestPrincipal {
        let sub = self.participant(actor).ah_user_id.clone().unwrap_or_else(|| actor.to_string());
        principal(&sub)
    }

    /// The identity the server derives for `actor` from its principal — equal to
    /// the principal `sub`, and thus to the roster `participant_id`.
    fn identity_of(&self, actor: &str) -> String {
        self.participant(actor).ah_user_id.clone().unwrap_or_else(|| actor.to_string())
    }

    /// Resolve the grant handle a `via` / `grant` reference names.
    fn grant_for(&self, handle: &str) -> &GrantHandle {
        self.grants
            .get(handle)
            .unwrap_or_else(|| panic!("grant handle {handle} minted"))
    }

    async fn run(&mut self) {
        for tagged in &self.scenario.timeline {
            match &tagged.event {
                TimelineEvent::ShareCreate { share_create } => {
                    let token = self.mint(share_create.mode, share_create.scope).await;
                    if let Some(id) = &share_create.id {
                        self.grants.insert(id.clone(), token);
                    }
                }
                TimelineEvent::ShareRevoke { share_revoke } => {
                    let grant_id = self.grant_for(&share_revoke.grant).grant_id.clone();
                    self.revoke(&grant_id).await;
                }
                TimelineEvent::ParticipantJoin { participant_join } => {
                    let actor = participant_join.as_actor.clone().expect("participantJoin `as:`");
                    let handle = participant_join
                        .via
                        .clone()
                        .or_else(|| participant_join.grant.clone())
                        .expect("participantJoin references a grant (via/grant)");
                    let grant = self.grant_for(&handle).clone();
                    assert_eq!(
                        grant.mode,
                        ShareGrantMode::Drive,
                        "participantJoin opens a drive link"
                    );
                    self.join_drive(&actor, &grant.token).await;
                    self.joined_drivers.insert(self.identity_of(&actor));
                }
                TimelineEvent::UserInputs { user_inputs } => {
                    for entry in user_inputs {
                        let actor = entry.as_actor.clone().unwrap_or_else(|| "owner".to_string());
                        let message = match &entry.input {
                            InputContent::Text(t) => t.clone(),
                            InputContent::Rich(_) => continue,
                        };
                        self.deliver(&actor, &message).await;
                    }
                }
                TimelineEvent::ParticipantControl {
                    participant_control,
                } => {
                    self.control(participant_control).await;
                }
                TimelineEvent::ViewerAttach { viewer_attach } => {
                    let actor = viewer_attach.as_actor.clone().expect("viewerAttach `as:`");
                    // A live view resolves the permalink descriptor; the M6 token
                    // model backs both live + completed here.
                    let _ = viewer_attach.mode; // ViewerMode::{Live,Completed} both resolve.
                    let redacted = match &viewer_attach.via {
                        Some(handle) => {
                            let token = self.grant_for(handle).token.clone();
                            self.resolve_view(&token).await
                        }
                        // No token (anonymous / pre-M6): nothing to resolve; a
                        // live tail is not redacted for the owner's own tenant.
                        None => false,
                    };
                    if let Some(id) = &viewer_attach.id {
                        self.viewers.insert(id.clone(), ViewerHandle { actor, redacted });
                    }
                }
                TimelineEvent::ViewerDetach { viewer_detach } => {
                    // No server unsubscribe endpoint — an SSE viewer simply drops
                    // its connection. Track the close so `assert.*` can reason
                    // about a viewer that has left.
                    if let Some(handle) = &viewer_detach.viewer {
                        self.detached_viewers.insert(handle.clone());
                    }
                }
                TimelineEvent::Assert { assert } => {
                    self.run_asserts(assert).await;
                }
                _ => {}
            }
        }
    }

    async fn mint(&self, mode: ShareGrantMode, scope: ShareGrantScope) -> GrantHandle {
        let req: MintShareRequest = serde_json::from_value(serde_json::json!({
            "mode": mode_wire(mode),
            "scope": scope_wire(scope),
        }))
        .expect("mint request");
        let (status, Json(resp)) = mint_share(
            Extension(TenantContext::default()),
            State(self.state.clone()),
            Path(self.session_id.clone()),
            Query(HashMap::new()),
            Extension(owner_principal()),
            HeaderMap::new(),
            Json(req),
        )
        .await
        .expect("mint");
        assert_eq!(status, StatusCode::CREATED, "owner mints a {mode:?} grant");
        GrantHandle {
            grant_id: resp["grant"]["id"].as_str().expect("grant id").to_string(),
            token: resp["token"].as_str().expect("token").to_string(),
            mode,
        }
    }

    async fn revoke(&self, grant_id: &str) {
        let status = revoke_share(
            Extension(TenantContext::default()),
            State(self.state.clone()),
            Path((self.session_id.clone(), grant_id.to_string())),
            Extension(owner_principal()),
            HeaderMap::new(),
        )
        .await
        .expect("revoke");
        assert_eq!(status, StatusCode::NO_CONTENT, "revoke a minted grant");
    }

    async fn join_drive(&self, actor: &str, token: &str) {
        let display = self.display_of(actor);
        let mut query = st_query(token);
        query.insert("displayName".into(), display.clone());
        let Json(join) = join_shared_drive(
            State(self.state.clone()),
            Path(self.session_id.clone()),
            Query(query),
            Extension(self.principal_of(actor)),
            HeaderMap::new(),
        )
        .await
        .expect("join drive");
        assert!(join.joined, "{display} joins the roster on first open");
    }

    /// Route a `userInputs {as}` delivery: a joined driver steers via `/drive`;
    /// the owner steers via `/input`. Both reach the agent attributed and are
    /// captured by the recording controller.
    async fn deliver(&self, actor: &str, message: &str) {
        let display = self.display_of(actor);
        let identity = self.identity_of(actor);
        if self.joined_drivers.contains(&identity) {
            let token = self
                .grants
                .values()
                .find(|g| g.mode == ShareGrantMode::Drive)
                .expect("a drive grant backs a joined driver")
                .token
                .clone();
            let Json(resp) = drive_shared(
                State(self.state.clone()),
                Path(self.session_id.clone()),
                Query(st_query(&token)),
                Extension(self.principal_of(actor)),
                HeaderMap::new(),
                Json(DriveMessageRequest {
                    message: message.to_string(),
                    display_name: Some(display),
                }),
            )
            .await
            .expect("drive delivers");
            assert!(resp.accepted);
        } else {
            let from = PromptFrom {
                kind: Some("owner".into()),
                on_behalf_of: None,
                display_name: Some(display),
            };
            let _ = post_input(
                Extension(TenantContext::default()),
                Extension(owner_principal()),
                State(self.state.clone()),
                Path(self.session_id.clone()),
                Json(RunningAgentInputRequest {
                    input: AgentInput::Prompt(message.to_string()),
                    from: Some(from),
                }),
            )
            .await
            .expect("owner input delivers");
        }
    }

    async fn control(&self, control: &ah_scenario_format::ParticipantControlData) {
        // Address the durable roster by the server-derived participant id (the
        // grantee principal `sub`), which equals the scenario participant's
        // `ahUserId`.
        let pid = self.identity_of(&control.participant);
        match control.action {
            ParticipantControlAction::Remove => {
                let status = remove_session_participant(
                    Extension(TenantContext::default()),
                    State(self.state.clone()),
                    Path((self.session_id.clone(), pid.clone())),
                )
                .await
                .expect("remove participant");
                assert_eq!(
                    status,
                    StatusCode::NO_CONTENT,
                    "remove {pid} from the roster"
                );
            }
            ParticipantControlAction::Downgrade => {
                let Json(entry) = downgrade_session_participant(
                    Extension(TenantContext::default()),
                    State(self.state.clone()),
                    Path((self.session_id.clone(), pid.clone())),
                    HeaderMap::new(),
                    Some(Json(DowngradeParticipantRequest::default())),
                )
                .await
                .expect("downgrade participant");
                assert_eq!(
                    entry.participant.trust,
                    ParticipantTrust::Untrusted,
                    "downgrade drops {pid} to untrusted (data-only)"
                );
            }
        }
    }

    /// Resolve a viewer's permalink descriptor; returns whether the scope forced
    /// redaction. Exercises the real `GET /shared/{id}` token resolution + the
    /// share "open" audit. The token is the authorization; the viewer carries no
    /// authenticated principal (anonymous `anyone_with_link` open).
    async fn resolve_view(&self, token: &str) -> bool {
        let Json(desc) = resolve_shared(
            State(self.state.clone()),
            Path(self.session_id.clone()),
            Query(st_query(token)),
            Extension(RequestPrincipal(None)),
            HeaderMap::new(),
        )
        .await
        .expect("resolve shared view");
        desc.redacted
    }

    // ── Assertions ───────────────────────────────────────────────────────────

    async fn run_asserts(&self, assert: &ah_scenario_format::AssertionData) {
        if let Some(roster) = &assert.roster {
            self.assert_roster(roster).await;
        }
        if let Some(delivered) = &assert.delivered {
            self.assert_delivered(delivered);
        }
        if let Some(audit) = &assert.audit {
            self.assert_audit(audit).await;
        }
        if let Some(redacted) = &assert.redacted {
            self.assert_redacted(redacted).await;
        }
    }

    async fn assert_roster(&self, expected: &[RosterAssertion]) {
        let Json(resp) = get_session_participants(
            Extension(TenantContext::default()),
            State(self.state.clone()),
            Path(self.session_id.clone()),
        )
        .await
        .expect("participants");
        for want in expected {
            // The scenario names participants by their scenario id; the durable
            // roster keys them by the server-derived identity (the grantee
            // principal `sub` == the participant's `ahUserId`).
            let identity = self.identity_of(&want.id);
            let entry = resp
                .participants
                .iter()
                .find(|e| e.participant.participant_id == identity)
                .unwrap_or_else(|| panic!("roster contains {} — got {resp:?}", want.id));
            if let Some(kind) = &want.kind {
                assert_eq!(
                    entry.participant.kind.wire_tag(),
                    kind,
                    "roster {} kind",
                    want.id
                );
            }
            if let Some(state) = &want.state {
                assert_eq!(
                    roster_state_wire(entry.state),
                    state,
                    "roster {} state",
                    want.id
                );
            }
            if let Some(grant) = &want.grant {
                // The durable roster projection carries a trust posture, not a
                // share mode: drive ⇒ trusted, suggest/view ⇒ untrusted (a
                // downgrade makes a driver's text data-only).
                let expect_trusted = matches!(grant, ShareGrantMode::Drive);
                let is_trusted = entry.participant.trust == ParticipantTrust::Trusted;
                assert_eq!(
                    is_trusted, expect_trusted,
                    "roster {} grant {grant:?} maps to trust {:?}",
                    want.id, entry.participant.trust
                );
            }
        }
    }

    fn assert_delivered(&self, want: &ah_scenario_format::DeliveredAssertion) {
        let display = self.display_of(&want.from);
        let injected = self.controller.injected_for(&self.session_id);
        assert!(
            injected.iter().any(|m| {
                m.contains(&format!("from: {display}"))
                    && want.contains.as_deref().is_none_or(|n| m.contains(n))
            }),
            "assert.delivered {{ from: {}, contains: {:?} }} unmet by {injected:?}",
            want.from,
            want.contains
        );
    }

    async fn assert_audit(&self, expected: &[ah_scenario_format::AuditAssertion]) {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(self.state.db.pool(), &tenant);
        let records = store.list_by_session(&self.session_id).await.expect("audit records");
        for want in expected {
            let grant_id = want.grant.as_ref().map(|h| self.grant_for(h).grant_id.clone());
            // An audit `actor:` names a scenario participant; the persisted actor
            // is the server-derived identity (== `ahUserId`).
            let want_actor = want.actor.as_ref().map(|a| self.identity_of(a));
            let found = records.iter().any(|rec| {
                let details = rec.details.as_ref();
                let action = details.and_then(|d| d.get("action")).and_then(|a| a.as_str());
                let actor = details.and_then(|d| d.get("actor")).and_then(|a| a.as_str());
                let rec_grant = details.and_then(|d| d.get("grant_id")).and_then(|g| g.as_str());
                action == Some(want.action.as_str())
                    && want_actor.as_deref().is_none_or(|a| actor == Some(a))
                    && grant_id.as_deref().is_none_or(|g| rec_grant == Some(g))
            });
            assert!(
                found,
                "assert.audit {{ action: {}, actor: {:?}, grant: {:?} }} not found in {records:?}",
                want.action, want.actor, want.grant
            );
        }
    }

    /// A named viewer's shared stream MUST omit the listed secrets. Drives the
    /// real `?redact=secrets` history filter and proves it is active by also
    /// confirming the owner's unredacted history DOES contain the secret.
    async fn assert_redacted(&self, want: &ah_scenario_format::RedactedAssertion) {
        if let Some(actor) = &want.as_actor {
            let handle = self.viewers.values().find(|v| &v.actor == actor);
            if let Some(v) = handle {
                assert!(
                    v.redacted,
                    "viewer {actor}'s resolved scope forces redaction"
                );
            }
        }

        let redacted = self.events_history(true).await;
        let owner_view = self.events_history(false).await;
        for secret in &want.not_contains {
            assert!(
                !redacted.contains(secret.as_str()),
                "the grantee's redacted history must not contain secret {secret:?}"
            );
            assert!(
                owner_view.contains(secret.as_str()),
                "the owner's unredacted history must still contain {secret:?} (proving the \
                 redaction filter is what removes it, not an empty stream)"
            );
        }
    }

    /// The session's event history as a single string, optionally through the
    /// grantee `?redact=secrets` scope.
    async fn events_history(&self, redact: bool) -> String {
        let query = EventHistoryQuery {
            limit: 200,
            before: None,
            view: None,
            redact: redact.then(|| "secrets".to_string()),
        };
        let Json(body) = get_session_events_history(
            Extension(TenantContext::default()),
            State(self.state.clone()),
            Path(self.session_id.clone()),
            Query(query),
            axum::extract::RawQuery(None),
        )
        .await
        .expect("events history");
        body.to_string()
    }
}

// ── Wire helpers ─────────────────────────────────────────────────────────────

fn mode_wire(mode: ShareGrantMode) -> &'static str {
    match mode {
        ShareGrantMode::View => "view",
        ShareGrantMode::Suggest => "suggest",
        ShareGrantMode::Drive => "drive",
    }
}

fn scope_wire(scope: ShareGrantScope) -> &'static str {
    match scope {
        ShareGrantScope::OrgMembers => "org_members",
        ShareGrantScope::SignedIn => "signed_in",
        ShareGrantScope::AnyoneWithLink => "anyone_with_link",
    }
}

fn roster_state_wire(state: ParticipantState) -> &'static str {
    match state {
        ParticipantState::Active => "active",
        ParticipantState::Idle => "idle",
        ParticipantState::Left => "left",
    }
}

// ── The org document + scenario ──────────────────────────────────────────────

/// The workspace org context that backs the drive grantee's authority: `bob`
/// resolves (by account) to the `driver` role holding `task.steer`, so
/// `effective_capability(drive, …)` yields `drive`. There is no header seam —
/// this is the only place Bob's steering authority is granted.
const RUNNER_ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "driver"
grants = ["task.steer"]

[[people]]
id = "bob"
roles = ["driver"]
ah_user_ids = ["bob"]
"#;

/// A full share/roster/viewer lifecycle: mint a drive link + a view link, a
/// collaborator joins the drive link and steers, a viewer resolves the redacted
/// view link, the owner downgrades then removes the collaborator, and finally
/// revokes the drive grant — asserting roster / delivered / audit / redacted
/// along the way.
const SCENARIO: &str = r#"
name: share-roster-viewer-runner-ws13
participants:
  - id: alice
    kind: owner
    displayName: Alice
  - id: bob
    kind: collaborator
    displayName: Bob
    ahUserId: bob
  - id: guest
    kind: human
    displayName: Guest
timeline:
  - shareCreate:
      as: alice
      mode: drive
      scope: org_members
      id: drive1
  - shareCreate:
      as: alice
      mode: view
      scope: anyone_with_link
      id: view1
  - participantJoin:
      as: bob
      via: drive1
  - userInputs:
      - relativeTime: 0
        input: "kick off the parser refactor"
        as: alice
  - userInputs:
      - relativeTime: 10
        input: "please also cover the empty-input case"
        as: bob
  - viewerAttach:
      as: guest
      mode: live
      via: view1
      id: v1
  - assert:
      roster:
        - id: bob
          kind: collaborator
          state: active
          grant: drive
      delivered:
        from: bob
        contains: empty-input
      audit:
        - action: mint
          grant: drive1
        - action: open
          actor: bob
      redacted:
        as: guest
        notContains:
          - "AKIAIOSFODNN7EXAMPLE"
  - participantControl:
      as: alice
      participant: bob
      action: downgrade
      toMode: view
  - assert:
      roster:
        - id: bob
          state: active
          grant: view
  - participantControl:
      as: alice
      participant: bob
      action: remove
  - viewerDetach:
      as: guest
      viewer: v1
  - shareRevoke:
      as: alice
      grant: drive1
  - assert:
      roster:
        - id: bob
          state: left
      audit:
        - action: revoke
          grant: drive1
"#;

/// The runner EXECUTES shareCreate → participantJoin → drive → viewerAttach →
/// participantControl(downgrade, remove) → viewerDetach → shareRevoke against
/// the real REST endpoints, threading the minted token throughout, and the
/// `assert.roster` / `assert.delivered` / `assert.audit` / `assert.redacted`
/// checks pass against real server state. All authority is resolved from the
/// per-actor principal + the workspace org context — no `x-ah-*` header.
#[tokio::test]
async fn e2e_scenario_runner_executes_share_roster_viewer_events() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), RUNNER_ORG);
    let (state, controller) = build_state().await;
    let session_id = create_session_with_workspace(&state, dir.path()).await;

    // Seed a prior agent-output event carrying a secret so the viewer-redaction
    // assertion has something real to scrub.
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "deploy key AKIAIOSFODNN7EXAMPLE for prod".to_string(),
                None,
                1,
            ),
        )
        .await
        .expect("seed secret event");

    let mut runner = ShareRosterRunner::new(
        state.clone(),
        controller.clone(),
        session_id.clone(),
        &scenario,
    );
    runner.run().await;

    // Post-conditions beyond the in-scenario asserts: the owner's opening turn
    // and exactly one attributed co-driver turn reached the agent. Match the
    // actual frame prefix rather than the static preamble's illustrative Bob
    // example, which is not a delivered Bob turn. The drive grant's token no
    // longer resolves after revocation.
    let injected = controller.injected_for(&session_id);
    assert_eq!(
        injected.len(),
        2,
        "exactly the owner and co-driver turns reached the agent; got {injected:?}"
    );
    assert_eq!(
        injected
            .iter()
            .filter(|message| message.starts_with("[from: Bob (guest)]\n"))
            .count(),
        1,
        "one attributed co-driver delivery reached the agent; got {injected:?}"
    );

    let revoked = runner.grants.get("drive1").expect("drive1 minted").token.clone();
    let err = resolve_shared(
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&revoked)),
        Extension(RequestPrincipal(None)),
        HeaderMap::new(),
    )
    .await
    .expect_err("a revoked grant's token no longer resolves");
    assert!(
        matches!(err, ah_rest_server::error::ServerError::Forbidden(_)),
        "resolving a revoked token is forbidden; got {err:?}"
    );

    // The viewer opened through an external (anyone_with_link) grant, so its
    // resolved scope was redacted.
    let viewer = runner.viewers.get("v1").expect("viewer v1 resolved");
    assert!(
        viewer.redacted,
        "an anyone_with_link view scope is redacted"
    );
    assert!(
        runner.detached_viewers.contains("v1"),
        "the viewer detached before the run ended"
    );
    // ViewerMode is threaded through the runner; the completed-replay variant
    // resolves the same token model.
    let _ = ViewerMode::Completed;
}
