// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M7** (item A10) — scenario-runner *driving* of the four
//! share/roster timeline events end-to-end.
//!
//! M7 deliverable 5 landed the `shareCreate` / `shareRevoke` / `participantJoin`
//! / `participantControl` scenario-format events + the `assert.roster` /
//! `assert.audit` assertions parse-only (mirroring M4's `viewerAttach`). This
//! test flips that from parse-only to *driven*: a scenario that mints a drive
//! grant (`shareCreate`), has a grantee open it (`participantJoin`), downgrades
//! the grantee (`participantControl`), and revokes the grant (`shareRevoke`) is
//! executed step-by-step against the **real** REST share/participant handlers
//! (`mint_share` / `join_shared_drive` / `downgrade_session_participant` /
//! `remove_session_participant` / `revoke_share`), and its `assert.roster` /
//! `assert.audit` blocks are validated against the real Manage-panel roster
//! (`GET /participants`) and the real share audit trail.
//!
//! The dispatch loop in [`drive_share_roster_scenario`] is the scenario-runner
//! step-dispatch: each of the four events maps to the same server handler the
//! Share Control UI drives, with grant handles (`shareCreate.id`) threaded to the
//! later events (`participantJoin.via`, `shareRevoke.grant`) that reference them.
//!
//! As in the M9 moderated-driving scenario test, authority is supplied by a
//! `StubGranteeResolver` (the successor to the retired `x-ah-*` header seam): the
//! owner mints/controls/revokes and the grantee's authority holds `task.steer`
//! so a drive join is authorized. Only that resolver seam is a test double; the
//! grant persistence, roster reconstruction, audit trail, and token
//! revocation/authorization all run for real.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Session-Sharing.md
//! @spec milestones/Session-Sharing.milestones.org
//! @spec specs/Scenario-Format.md

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{AuditEventStore, TenantContext};
use ah_rest_api_contract::sharing::{MintShareRequest, ShareListResponse, ShareMode, ShareScope};
use ah_rest_api_contract::{
    CreateTaskRequest, DowngradeParticipantRequest, OutputConfig, ParticipantKind,
    ParticipantState, ParticipantTrust, RepoConfig, RepoMode, RosterEntry, RuntimeConfig,
    RuntimeType, SessionParticipantsResponse, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::sessions::{
    downgrade_session_participant, get_session_participants, remove_session_participant,
};
use ah_rest_server::handlers::sharing::{
    join_shared_drive, list_shares, mint_share, resolve_shared, revoke_share,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_scenario_format::{
    AssertionData, ParticipantControlAction, Scenario, ScenarioParticipant, ShareGrantMode,
    ShareGrantScope, TimelineEvent,
};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use std::sync::Mutex;

// ── The lifecycle scenario the runner drives ─────────────────────────────────
//
// A drive grant is minted by the owner, opened by a grantee (Bob) who joins the
// roster as a Collaborator, then downgraded by the owner, then revoked. Two
// `assert` blocks pin the roster + audit trail the Manage panel surfaces.

const SCENARIO: &str = r#"
name: share-roster-lifecycle
participants:
  - id: owner
    kind: owner
    displayName: Owner
  - id: bob
    kind: collaborator
    grant: drive
    displayName: Bob
    ahUserId: ah_user_bob
timeline:
  - shareCreate:
      as: owner
      mode: drive
      scope: org_members
      ttl: 24h
      id: share-1
  - participantJoin:
      as: bob
      via: share-1
  - assert:
      roster:
        - id: bob
          kind: collaborator
          state: active
          grant: drive
      audit:
        - action: mint
          actor: owner
          grant: share-1
  - participantControl:
      as: owner
      participant: bob
      action: downgrade
      toMode: view
  - assert:
      roster:
        - id: bob
          kind: collaborator
          state: active
          grant: view
  - shareRevoke:
      as: owner
      grant: share-1
  - assert:
      audit:
        - action: revoke
          grant: share-1
"#;

// ── Recording task-controller (mirrors the M8/M9 harness) ────────────────────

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
    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Convert a scenario TTL string (`24h` / `7d` / `1h` / `30m`) into an absolute
/// `expires_at` (unix epoch seconds). `None` (or an unparseable unit) = no expiry.
fn ttl_to_expires_at(ttl: Option<&str>) -> Option<i64> {
    let ttl = ttl?.trim();
    if ttl.len() < 2 {
        return None;
    }
    let (num, unit) = ttl.split_at(ttl.len() - 1);
    let n: i64 = num.parse().ok()?;
    let secs = match unit {
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => return None,
    };
    Some(now_secs() + secs)
}

fn to_share_mode(m: ShareGrantMode) -> ShareMode {
    match m {
        ShareGrantMode::View => ShareMode::View,
        ShareGrantMode::Suggest => ShareMode::Suggest,
        ShareGrantMode::Drive => ShareMode::Drive,
    }
}

fn to_share_scope(s: ShareGrantScope) -> ShareScope {
    match s {
        ShareGrantScope::OrgMembers => ShareScope::OrgMembers,
        ShareGrantScope::SignedIn => ShareScope::SignedIn,
        ShareGrantScope::AnyoneWithLink => ShareScope::AnyoneWithLink,
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "share-roster lifecycle".into(),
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

async fn build_state() -> (AppState, Arc<StubGranteeResolver>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    // The owner mints/controls/revokes and the grantee's authority holds
    // `task.steer` (unrestricted), so the drive join is authorized. This is the
    // clean successor to the retired `x-ah-*` header authority seam.
    let stub = Arc::new(StubGranteeResolver::owner());
    state.grantee_resolver = stub.clone();
    state.task_controller = Some(Arc::new(RecordingController::default()));
    (state, stub)
}

async fn create_running_session(state: &AppState) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

fn user_headers(user_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    headers
}

// ── Assertion evaluation against the real surfaces ───────────────────────────

/// Fetch the live Manage-panel roster (`GET /participants`).
async fn fetch_roster(state: &AppState, session_id: &str) -> Vec<RosterEntry> {
    let Json(SessionParticipantsResponse { participants, .. }) = get_session_participants(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
    )
    .await
    .expect("roster read");
    participants
}

/// One recorded share audit line, projected from the `audit_events` store:
/// `(action, grant_id, actor)` parsed from `path = share:{action}:{grant_id}`
/// and the `details.actor` field.
fn audit_lines(records: &[ah_local_db::AuditEventRecord]) -> Vec<(String, String, Option<String>)> {
    records
        .iter()
        .filter_map(|r| {
            let mut parts = r.path.splitn(3, ':');
            if parts.next()? != "share" {
                return None;
            }
            let action = parts.next()?.to_string();
            let grant = parts.next()?.to_string();
            let actor = r
                .details
                .as_ref()
                .and_then(|d| d.get("actor"))
                .and_then(|a| a.as_str())
                .map(str::to_string);
            Some((action, grant, actor))
        })
        .collect()
}

/// Validate an `assert` block's `roster` + `audit` sub-assertions against the
/// real roster read and the real audit trail. `grant_ids` maps a `shareCreate`
/// handle to the minted grant id (so `assert.audit[].grant` handles resolve).
async fn evaluate_assert(
    state: &AppState,
    session_id: &str,
    assert: &AssertionData,
    grant_ids: &HashMap<String, String>,
) {
    if let Some(expected) = &assert.roster {
        let roster = fetch_roster(state, session_id).await;
        for want in expected {
            let entry = roster
                .iter()
                .find(|e| e.participant.participant_id == want.id)
                .unwrap_or_else(|| panic!("participant {} on the roster", want.id));
            if let Some(kind) = &want.kind {
                assert_eq!(
                    entry.participant.kind.wire_tag(),
                    kind,
                    "roster {} kind",
                    want.id
                );
            }
            if let Some(st) = &want.state {
                let got = match entry.state {
                    ParticipantState::Active => "active",
                    ParticipantState::Idle => "idle",
                    ParticipantState::Left => "left",
                };
                assert_eq!(got, st, "roster {} state", want.id);
            }
            if let Some(grant) = &want.grant {
                // The durable roster carries a trust posture, not a share mode: a
                // drive grantee is Trusted; a downgrade (to view/suggest) lowers
                // them to Untrusted (data-only). Map the expected grant mode onto
                // that posture.
                let expected_trust = match grant {
                    ShareGrantMode::Drive => ParticipantTrust::Trusted,
                    ShareGrantMode::View | ShareGrantMode::Suggest => ParticipantTrust::Untrusted,
                };
                assert_eq!(
                    entry.participant.trust, expected_trust,
                    "roster {} grant/trust posture",
                    want.id
                );
            }
        }
    }

    if let Some(expected) = &assert.audit {
        let tenant = TenantContext::default();
        let store = AuditEventStore::new(state.db.pool(), &tenant);
        let records = store.list_by_session(session_id).await.expect("audit read");
        let lines = audit_lines(&records);
        for want in expected {
            let want_grant = want.grant.as_ref().and_then(|h| grant_ids.get(h)).cloned();
            let matched = lines.iter().any(|(action, grant, actor)| {
                action == &want.action
                    && want_grant.as_ref().is_none_or(|g| g == grant)
                    && want.actor.as_ref().is_none_or(|a| actor.as_deref() == Some(a.as_str()))
            });
            assert!(
                matched,
                "assert.audit {{ action: {}, actor: {:?}, grant: {:?} }} unmet by {lines:?}",
                want.action, want.actor, want.grant
            );
        }
    }
}

// ── The scenario-runner step-dispatch for the four M7 share/roster events ─────

/// The grants a scenario run minted, keyed by `shareCreate` handle, so the
/// caller can make post-run assertions (list / token-resolve) on real grants.
struct DrivenGrants {
    /// handle → minted grant id.
    ids: HashMap<String, String>,
    /// handle → minted opaque capability token.
    tokens: HashMap<String, String>,
}

/// Drive a parsed scenario's share/roster timeline against the real REST
/// handlers, returning the grants it minted.
async fn drive_share_roster_scenario(
    state: &AppState,
    scenario: &Scenario,
    session_id: &str,
) -> DrivenGrants {
    let find = |id: &str| -> &ScenarioParticipant {
        scenario
            .participants
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("participant {id} declared"))
    };

    // Grant handles → minted (token, grant_id), populated as the timeline mints.
    let mut grant_tokens: HashMap<String, String> = HashMap::new();
    let mut grant_ids: HashMap<String, String> = HashMap::new();

    for tagged in &scenario.timeline {
        match &tagged.event {
            // shareCreate → POST /sessions/{id}/shares (mint a capability grant).
            TimelineEvent::ShareCreate { share_create } => {
                let actor = share_create.as_actor.clone().unwrap_or_else(|| "owner".into());
                let req = MintShareRequest {
                    mode: to_share_mode(share_create.mode),
                    scope: to_share_scope(share_create.scope),
                    expires_at: ttl_to_expires_at(share_create.ttl.as_deref()),
                    max_drivers: None,
                    approval_policy: None,
                };
                let (status, Json(resp)) = mint_share(
                    Extension(TenantContext::default()),
                    State(state.clone()),
                    Path(session_id.to_string()),
                    Query(HashMap::new()),
                    Extension(RequestPrincipal(None)),
                    user_headers(&actor),
                    Json(req),
                )
                .await
                .expect("shareCreate mints a real grant");
                assert_eq!(status, StatusCode::CREATED);
                let token = resp["token"].as_str().expect("token").to_string();
                let grant_id = resp["grant"]["id"].as_str().expect("grant id").to_string();
                if let Some(handle) = &share_create.id {
                    grant_tokens.insert(handle.clone(), token);
                    grant_ids.insert(handle.clone(), grant_id);
                }
            }

            // participantJoin → POST /shared/{id}/join?st= (open a drive link).
            TimelineEvent::ParticipantJoin { participant_join } => {
                let actor = participant_join.as_actor.clone().expect("`as:` joiner");
                let display = find(&actor).display_name.clone().unwrap_or_else(|| actor.clone());
                // Resolve the grant handle the join opens through (`via` handle or
                // an explicit `grant` handle).
                let handle = participant_join
                    .via
                    .as_deref()
                    .or(participant_join.grant.as_deref())
                    .expect("participantJoin references a grant handle");
                let token = grant_tokens
                    .get(handle)
                    .unwrap_or_else(|| panic!("join references minted grant {handle}"))
                    .clone();
                let params = HashMap::from([
                    ("st".to_string(), token),
                    ("displayName".to_string(), display),
                ]);
                let Json(join) = join_shared_drive(
                    State(state.clone()),
                    Path(session_id.to_string()),
                    Query(params),
                    Extension(RequestPrincipal(None)),
                    user_headers(&actor),
                )
                .await
                .expect("participantJoin opens the drive link");
                assert!(join.joined, "a first join adds {actor} to the roster");
                assert_eq!(join.participant_id, actor);
            }

            // participantControl → PATCH (downgrade) / DELETE (remove) the roster
            // participant.
            TimelineEvent::ParticipantControl {
                participant_control,
            } => {
                let actor = participant_control.as_actor.clone().unwrap_or_else(|| "owner".into());
                match participant_control.action {
                    ParticipantControlAction::Downgrade => {
                        let Json(entry) = downgrade_session_participant(
                            Extension(TenantContext::default()),
                            State(state.clone()),
                            Path((
                                session_id.to_string(),
                                participant_control.participant.clone(),
                            )),
                            user_headers(&actor),
                            Some(Json(DowngradeParticipantRequest {
                                to_mode: participant_control.to_mode.map(|m| match m {
                                    ShareGrantMode::View => "view".to_string(),
                                    ShareGrantMode::Suggest => "suggest".to_string(),
                                    ShareGrantMode::Drive => "drive".to_string(),
                                }),
                            })),
                        )
                        .await
                        .expect("participantControl downgrade re-emits the participant");
                        assert_eq!(
                            entry.participant.trust,
                            ParticipantTrust::Untrusted,
                            "downgrade lowers the participant's trust"
                        );
                    }
                    ParticipantControlAction::Remove => {
                        let status = remove_session_participant(
                            Extension(TenantContext::default()),
                            State(state.clone()),
                            Path((
                                session_id.to_string(),
                                participant_control.participant.clone(),
                            )),
                        )
                        .await
                        .expect("participantControl remove appends a Left transition");
                        assert_eq!(status, StatusCode::NO_CONTENT);
                    }
                }
            }

            // shareRevoke → DELETE /sessions/{id}/shares/{grant_id}.
            TimelineEvent::ShareRevoke { share_revoke } => {
                let actor = share_revoke.as_actor.clone().unwrap_or_else(|| "owner".into());
                let grant_id = grant_ids
                    .get(&share_revoke.grant)
                    .unwrap_or_else(|| {
                        panic!("revoke references minted grant {}", share_revoke.grant)
                    })
                    .clone();
                let status = revoke_share(
                    Extension(TenantContext::default()),
                    State(state.clone()),
                    Path((session_id.to_string(), grant_id)),
                    Extension(RequestPrincipal(None)),
                    user_headers(&actor),
                )
                .await
                .expect("shareRevoke revokes the grant");
                assert_eq!(status, StatusCode::NO_CONTENT);
            }

            // assert.roster / assert.audit → validate the real Manage-panel roster
            // and share audit trail after the events driven so far.
            TimelineEvent::Assert { assert } => {
                evaluate_assert(state, session_id, assert, &grant_ids).await;
            }

            _ => {}
        }
    }

    DrivenGrants {
        ids: grant_ids,
        tokens: grant_tokens,
    }
}

/// A scenario runs shareCreate (drive) → participantJoin → participantControl
/// (downgrade) → shareRevoke end-to-end against the real REST handlers, with the
/// `assert.roster` / `assert.audit` blocks validated against the real roster and
/// audit trail. After the run: the grant existed and is now revoked, the grantee
/// is on the roster (downgraded, still active), and the token no longer resolves.
#[tokio::test]
async fn e2e_scenario_share_roster_lifecycle_driven() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    let (state, _stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    // Drive the whole lifecycle; keep the minted grant id + token so we can prove
    // the revoke (driven inside the run) invalidated the previously-valid token.
    let grants = drive_share_roster_scenario(&state, &scenario, &session_id).await;
    let grant_id = grants.ids.get("share-1").expect("share-1 minted").clone();
    let token = grants.tokens.get("share-1").expect("share-1 token").clone();

    // The grant existed and is now revoked (its token is invalidated without
    // touching the session or any other grant).
    let Json(ShareListResponse { shares }) = list_shares(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.clone()),
        Extension(RequestPrincipal(None)),
    )
    .await
    .expect("list shares");
    let grant = shares.iter().find(|g| g.id == grant_id).expect("the minted grant is listed");
    assert!(
        grant.revoked_at.is_some(),
        "shareRevoke set revoked_at on the grant"
    );

    // The grantee is on the roster: joined via the drive link, then downgraded to
    // Untrusted by the owner while staying Active (a downgraded driver is not
    // removed).
    let roster = fetch_roster(&state, &session_id).await;
    let bob = roster
        .iter()
        .find(|e| e.participant.participant_id == "bob")
        .expect("bob joined the roster");
    assert_eq!(bob.participant.kind, ParticipantKind::Collaborator);
    assert_eq!(bob.state, ParticipantState::Active);
    assert_eq!(
        bob.participant.trust,
        ParticipantTrust::Untrusted,
        "the owner's downgrade removed bob's drive capability"
    );

    // Revocation invalidated the token: resolving the permalink with the grant's
    // own (previously-valid) token now fails closed.
    let resolve = resolve_shared(
        State(state.clone()),
        Path(session_id.clone()),
        Query(HashMap::from([("st".to_string(), token)])),
        Extension(RequestPrincipal(None)),
        HeaderMap::new(),
    )
    .await;
    assert!(
        resolve.is_err(),
        "the revoked grant's token no longer resolves to a shared view"
    );
}
