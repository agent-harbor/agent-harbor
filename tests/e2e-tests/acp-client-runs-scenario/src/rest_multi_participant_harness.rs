// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-participant session-sharing + org-context RBAC + moderated-driving E2E
//! runner -- only the ACP agent's scripted LLM turn is mocked.
//!
//! This runner boots the REAL Agent Harbor REST server (`MultiTenant` mode with
//! a live SQLite DB, the production [`DefaultGranteeResolver`], the real
//! share/suggestion/participant handlers, roster, audit, and a REAL `mock-agent`
//! process), then replays an [`ah_scenario_format::Scenario`] timeline OVER REAL
//! HTTP using one authenticated [`RestClient`](ah_rest_client::RestClient) per
//! participant.
//!
//! Every authorization decision is the server's: each participant presents an
//! HS256 JWT whose `sub` the server matches against a person's `ah-user-ids` in
//! the merged org configuration (org/team fragment), deriving authority from that person's role
//! grants. There is NO `StubGranteeResolver` and no recording transport. The
//! HTTP delivery controller forwards stable operations into a production
//! [`GenericLocalTaskManager`], whose real subscriber registry talks to the
//! real `ah agent start` launcher and its [`AcpAgentSession`].
//!
//! The mock-agent is the only fake: the delivery operation, socket protocol,
//! ACP `session/prompt` request/response, persistence, and moderation stack all
//! execute production code.

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::sharing::{ApprovalPolicy, GranteeIdentity, MintShareRequest, ShareMode};
use ah_rest_server::dependencies::TaskController;
use ah_scenario_format::{Scenario, ShareGrantMode, SuggestDecisionKind, TimelineEvent};
use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use tempfile::TempDir;
use tracing::{info, warn};

use crate::local_task_harness::{LocalTaskHarness, LocalTaskHarnessBuilder};
use crate::rest_task_harness::{RestTaskHarness, RestTaskHarnessBuilder};

/// A minted share grant handle (its capability token + granted mode).
#[derive(Clone, Debug)]
struct ShareHandle {
    token: String,
    grant_id: String,
    mode: ShareGrantMode,
}

/// The result of running one multi-participant scenario to completion.
#[derive(Debug, Default)]
pub struct RunOutcome {
    /// The launched session id.
    pub session_id: String,
    /// Number of timeline events dispatched.
    pub events_dispatched: usize,
    /// Number of assertion blocks evaluated.
    pub assertions_checked: usize,
}

/// Runs a multi-participant scenario against a REAL, only-LLM-mocked stack.
pub struct MultiParticipantScenarioRunner {
    scenario: Scenario,
    harness: RestTaskHarness,
    /// The tenant every participant's JWT is scoped to (retained for parity with
    /// the harness config; the per-request tenant is resolved server-side).
    #[allow(dead_code)]
    org_id: String,
    /// shareCreate `id` handle → minted grant.
    shares: HashMap<String, ShareHandle>,
    /// participant id → the share token they joined with (for suggest submits).
    participant_tokens: HashMap<String, String>,
    /// suggestPropose `id` handle → server suggestion id.
    proposals: HashMap<String, String>,
    /// Bridge from the REST controller seam to the production local task
    /// manager registry used by the real launcher.
    prompt_controller: Arc<ProductionPromptController>,
    /// Owns the production local task manager, launcher, and ACP agent process.
    prompt_harness: Option<LocalTaskHarness>,
    prompt_scenario_path: PathBuf,
    /// Append-only child-process evidence for every ACP `session/prompt`.
    prompt_trace_path: PathBuf,
    /// Exact fully-framed delivery most recently accepted by approval REST.
    expected_delivered_prompt: Option<String>,
    /// Keeps the seed repo alive for the harness lifetime.
    _repo_dir: TempDir,
    events_dispatched: usize,
    assertions_checked: usize,
}

#[derive(Default)]
struct ProductionPromptController {
    manager: tokio::sync::RwLock<Option<Arc<ah_core::local_task_manager::GenericLocalTaskManager>>>,
}

struct EnvironmentRestore {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvironmentRestore {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvironmentRestore {
    fn drop(&mut self) {
        match self.previous.as_ref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

impl ProductionPromptController {
    async fn install(&self, manager: Arc<ah_core::local_task_manager::GenericLocalTaskManager>) {
        *self.manager.write().await = Some(manager);
    }

    async fn manager(
        &self,
        session_id: &str,
    ) -> Result<
        Arc<ah_core::local_task_manager::GenericLocalTaskManager>,
        ah_core::structured_prompt::StructuredPromptDeliveryError,
    > {
        self.manager.read().await.clone().ok_or_else(|| {
            ah_core::structured_prompt::StructuredPromptDeliveryError::unavailable(session_id)
        })
    }
}

#[async_trait]
impl TaskController for ProductionPromptController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        let Some(manager) = self.manager.read().await.clone() else {
            return false;
        };
        manager.structured_prompt_ready(session_id).await
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        let operation_id = uuid::Uuid::new_v4().to_string();
        self.send_prompt_operation(session_id, &operation_id, message).await
    }

    async fn send_prompt_operation(
        &self,
        session_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.manager(session_id)
            .await?
            .send_prompt_operation(session_id, operation_id, message.as_bytes().to_vec())
            .await
    }
}

impl MultiParticipantScenarioRunner {
    /// Build a runner from a scenario file path, a mock-agent turn-script path,
    /// and an operation timeout. Seeds a plain git repo workspace, wires
    /// multi-participant auth, and registers every participant — but does NOT
    /// launch the session yet (the org config fragment is seeded at launch, once
    /// the server DB is up).
    pub async fn new(
        scenario_path: &Path,
        mock_agent_scenario_path: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        // Load the scenario directly (bypass load-time timeline validation: the
        // participants/share/suggest timeline is interpreted by THIS runner, not
        // by the mock-agent).
        let yaml = std::fs::read_to_string(scenario_path)
            .with_context(|| format!("read scenario {}", scenario_path.display()))?;
        let scenario: Scenario = serde_yaml::from_str(&yaml)
            .with_context(|| format!("parse scenario {}", scenario_path.display()))?;
        ensure!(
            !scenario.participants.is_empty(),
            "multi-participant scenario must declare participants"
        );

        // Seed a plain git repo as the session workspace. CFG4: the org roster is
        // no longer a workspace file — it is written as an org/team config
        // fragment into the server DB after the server starts (see `run`), so the
        // resolver derives authority from configuration, not a workspace org.toml.
        let repo_dir = tempfile::Builder::new()
            .prefix("ah-multi-participant-repo-")
            .tempdir()
            .context("create seed repo tempdir")?;
        // Validate the roster maps to a non-empty org config document up front
        // (fail fast before booting the server if the scenario grants nobody).
        let _ = build_org_fragment_document(&scenario)?;
        init_git_repo(repo_dir.path()).context("seed git repo")?;

        let org_id = uuid::Uuid::new_v4().to_string();
        let jwt_secret = "multi-participant-e2e-hs256-secret-key-32bytes-min-0123456789";

        let prompt_controller = Arc::new(ProductionPromptController::default());

        // The initial owner prompt (the first `userInputs` entry) seeds the task;
        // the mock-agent stays live to receive later injected/approved messages.
        let initial_prompt = first_user_input(&scenario)
            .map(|(_, text)| text)
            .unwrap_or_else(|| "begin the task".to_string());

        let mut harness = RestTaskHarnessBuilder::new(mock_agent_scenario_path.to_path_buf())
            .working_dir(repo_dir.path().to_path_buf())
            .working_copy_mode("in_place")
            .timeout(timeout)
            .prompt(initial_prompt)
            .multi_participant_auth(jwt_secret, org_id.clone())
            .task_controller(prompt_controller.clone())
            .build()
            .await
            .context("build multi-participant harness")?;

        // Register every participant + designate the owner for the internal client.
        let mut owner_id: Option<String> = None;
        for p in &scenario.participants {
            let ah_user_id = p.ah_user_id.clone().unwrap_or_else(|| p.id.clone());
            let display = p.display_name.clone().unwrap_or_else(|| p.id.clone());
            let roles = p.org_role.clone().into_iter().collect::<Vec<_>>();
            harness.register_participant(p.id.clone(), ah_user_id, roles, display);
            if owner_id.is_none() && p.kind.as_deref() == Some("owner") {
                owner_id = Some(p.id.clone());
            }
        }
        let owner_id = owner_id
            .or_else(|| scenario.participants.first().map(|p| p.id.clone()))
            .context("scenario has no participants")?;
        harness.set_owner_participant(owner_id);

        let prompt_trace_path = repo_dir.path().join("mock-agent-prompt-trace.jsonl");
        Ok(Self {
            scenario,
            harness,
            org_id,
            shares: HashMap::new(),
            participant_tokens: HashMap::new(),
            proposals: HashMap::new(),
            prompt_controller,
            prompt_harness: None,
            prompt_scenario_path: mock_agent_scenario_path.to_path_buf(),
            prompt_trace_path,
            expected_delivered_prompt: None,
            _repo_dir: repo_dir,
            events_dispatched: 0,
            assertions_checked: 0,
        })
    }

    /// Launch the session, seed + guard the org configuration, then replay the timeline
    /// over real HTTP and evaluate every assertion.
    pub async fn run(&mut self) -> Result<RunOutcome> {
        let session_id = self.harness.launch_session().await.context("launch session")?;
        self.harness
            .wait_for_live_session(&session_id)
            .await
            .context("wait for live multi-participant session")?;
        info!(session_id = %session_id, "multi-participant session launched");

        // Launch a real interactive ACP consumer under the exact REST session
        // identity, then install its production task-manager registry behind
        // the REST controller seam. This is the cross-surface handoff the E2E
        // exists to prove: HTTP -> durable operation -> production registry ->
        // launcher socket -> AcpAgentSession::send_prompt -> mock ACP agent.
        let mut prompt_harness = LocalTaskHarnessBuilder::new(self.prompt_scenario_path.clone())
            .working_dir(self._repo_dir.path().to_path_buf())
            .session_id(session_id.clone())
            .timeout(self.harness.timeout())
            .idle_timeout(Duration::from_secs(2))
            .build()
            .await
            .context("build production prompt-consumer harness")?;
        let prompt_trace_env =
            EnvironmentRestore::set("MOCK_AGENT_PROMPT_TRACE", &self.prompt_trace_path);
        let prompt_launch = prompt_harness.launch().await;
        drop(prompt_trace_env);
        prompt_launch.context("launch production ACP prompt consumer")?;
        let manager = prompt_harness
            .task_manager_handle()
            .context("production prompt harness did not retain its task manager")?;
        self.prompt_controller.install(manager.clone()).await;
        let deadline = tokio::time::Instant::now() + self.harness.timeout();
        while !manager.structured_prompt_ready(&session_id).await {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "production ACP prompt subscriber did not become ready"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.prompt_harness = Some(prompt_harness);

        // CFG4: now that the server (and its DB) is up, write the org roster as
        // the authoritative org/team config fragment. The `DefaultGranteeResolver`
        // reads this merged configuration to derive every grantee's authority.
        let org_document = build_org_fragment_document(&self.scenario)?;
        self.harness
            .seed_org_fragment(org_document)
            .await
            .context("seed org config fragment")?;

        // CRITICAL guard: without the org configuration the resolver fail-closes
        // every grantee to viewer and RBAC assertions pass vacuously.
        self.harness.assert_org_config_present().await?;
        info!("org config fragment present in server DB (authority from configuration)");

        let events = self.scenario.timeline.clone();
        let initial_event_idx = first_user_input(&self.scenario).map(|(idx, _)| idx);

        for (idx, tagged) in events.iter().enumerate() {
            // The first userInputs event was already delivered as the launch prompt.
            if Some(idx) == initial_event_idx {
                continue;
            }
            self.dispatch(&tagged.event)
                .await
                .with_context(|| format!("dispatch timeline event #{idx}"))?;
        }

        Ok(RunOutcome {
            session_id,
            events_dispatched: self.events_dispatched,
            assertions_checked: self.assertions_checked,
        })
    }

    /// Clean up the harness (stop the agent + server).
    pub async fn cleanup(&mut self) -> Result<()> {
        use crate::test_harness::TestHarness;
        let prompt_result = match self.prompt_harness.as_mut() {
            Some(prompt_harness) => prompt_harness.cleanup().await,
            None => Ok(()),
        };
        let rest_result = self.harness.cleanup().await;
        match (prompt_result, rest_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(prompt_error), Ok(())) => Err(prompt_error),
            (Ok(()), Err(rest_error)) => Err(rest_error),
            (Err(prompt_error), Err(rest_error)) => Err(anyhow::anyhow!(
                "prompt-harness cleanup failed: {prompt_error:#}; REST-harness cleanup failed: {rest_error:#}"
            )),
        }
    }

    fn session_id(&self) -> Result<String> {
        self.harness.session_id().map(str::to_string).context("no session id")
    }

    async fn dispatch(&mut self, event: &TimelineEvent) -> Result<()> {
        match event {
            TimelineEvent::UserInputs { user_inputs } => {
                for entry in user_inputs {
                    let actor = entry.as_actor.clone().unwrap_or_else(|| self.owner_id());
                    let text = input_text(&entry.input);
                    self.run_user_input(&actor, &text).await?;
                    self.events_dispatched += 1;
                }
            }
            TimelineEvent::ShareCreate { share_create } => {
                let actor = share_create.as_actor.clone().unwrap_or_else(|| self.owner_id());
                self.run_share_create(&actor, share_create).await?;
                self.events_dispatched += 1;
            }
            TimelineEvent::ParticipantJoin { participant_join } => {
                let actor =
                    participant_join.as_actor.clone().context("participantJoin requires `as`")?;
                self.run_participant_join(&actor, participant_join).await?;
                self.events_dispatched += 1;
            }
            TimelineEvent::SuggestPropose { suggest_propose } => {
                let actor =
                    suggest_propose.as_actor.clone().context("suggestPropose requires `as`")?;
                self.run_suggest_propose(&actor, suggest_propose).await?;
                self.events_dispatched += 1;
            }
            TimelineEvent::SuggestResolve { suggest_resolve } => {
                let actor =
                    suggest_resolve.as_actor.clone().context("suggestResolve requires `as`")?;
                self.run_suggest_resolve(&actor, suggest_resolve).await?;
                self.events_dispatched += 1;
            }
            TimelineEvent::ParticipantControl {
                participant_control,
            } => {
                let actor = participant_control.as_actor.clone().unwrap_or_else(|| self.owner_id());
                self.run_participant_control(&actor, participant_control).await?;
                self.events_dispatched += 1;
            }
            TimelineEvent::Assert { assert } => {
                self.run_assertions(assert).await?;
                self.assertions_checked += 1;
            }
            // Non-actionable events (status/log/screenshot/complete/etc.) are
            // ignored by this REST-driven runner.
            other => {
                warn!(?other, "ignoring non-actionable timeline event");
            }
        }
        Ok(())
    }

    fn owner_id(&self) -> String {
        self.scenario
            .participants
            .iter()
            .find(|p| p.kind.as_deref() == Some("owner"))
            .or_else(|| self.scenario.participants.first())
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "owner".to_string())
    }

    fn display_of(&self, participant_id: &str) -> String {
        self.harness
            .participant_identity(participant_id)
            .map(|i| i.display_name.clone())
            .unwrap_or_else(|| participant_id.to_string())
    }

    fn grantee_identity(&self, participant_id: &str) -> GranteeIdentity {
        let user_id = self
            .harness
            .participant_identity(participant_id)
            .map(|i| i.ah_user_id.clone())
            .unwrap_or_else(|| participant_id.to_string());
        GranteeIdentity { user_id }
    }

    async fn run_user_input(&mut self, actor: &str, text: &str) -> Result<()> {
        let session_id = self.session_id()?;
        let client = self.harness.participant_client(actor)?;
        let req = ah_rest_api_contract::SessionPromptRequest {
            prompt: text.to_string(),
            from: None,
            operation_id: None,
        };
        client
            .prompt_session(&session_id, &req)
            .await
            .with_context(|| format!("{actor} prompt_session"))?;
        info!(%actor, "delivered userInput prompt over REST");
        Ok(())
    }

    async fn run_share_create(
        &mut self,
        actor: &str,
        data: &ah_scenario_format::ShareCreateData,
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let client = self.harness.participant_client(actor)?;
        let mode = map_share_mode(data.mode);
        // A suggest share carries an auto-within-boundary approval policy so the
        // hold-vs-deliver outcome is causally driven by the suggester's org role:
        // a task.steer holder auto-approves within the boundary, a suggest-capped
        // role is held for a human. This makes the RBAC cap real, not incidental.
        let approval_policy =
            matches!(mode, ShareMode::Suggest).then_some(ApprovalPolicy::AutoWithinBoundary);
        let req = MintShareRequest {
            mode,
            scope: ah_config_types::sharing::ShareScope::OrgMembers,
            expires_at: None,
            max_drivers: None,
            approval_policy,
        };
        let resp = client
            .create_session_share(&session_id, &req)
            .await
            .with_context(|| format!("{actor} create_session_share"))?;
        let handle = ShareHandle {
            token: resp.token.clone(),
            grant_id: resp.grant.id.clone(),
            mode: data.mode,
        };
        if let Some(id) = &data.id {
            self.shares.insert(id.clone(), handle);
        }
        info!(%actor, grant_id = %resp.grant.id, "minted share over REST");
        Ok(())
    }

    async fn run_participant_join(
        &mut self,
        actor: &str,
        data: &ah_scenario_format::ParticipantJoinData,
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let handle = self.resolve_share_handle(data.via.as_deref(), data.grant.as_deref())?;
        let client = self.harness.participant_client(actor)?;
        let identity = self.grantee_identity(actor);

        match handle.mode {
            ShareGrantMode::Drive => {
                client
                    .join_shared(&session_id, &handle.token, &identity)
                    .await
                    .with_context(|| format!("{actor} join_shared (drive)"))?;
                info!(%actor, "joined drive share (roster)");
            }
            // A suggest / view grantee "opens" the shared view; the roster entry
            // is created by the server when their suggestion is approved. The
            // view resolve is best-effort — the capability token itself (used by
            // the subsequent suggest submit) is the authority, so a non-2xx here
            // must not abort the core moderated-driving flow.
            _ => match client
                .resolve_shared_as(&session_id, &handle.token, None, Some(&identity))
                .await
            {
                Ok(_) => info!(%actor, "opened suggest/view share"),
                Err(e) => {
                    warn!(%actor, error = %e, "resolve_shared (suggest/view) failed; continuing with the capability token")
                }
            },
        }
        // Remember the token so a later suggestPropose submits as this grantee.
        self.participant_tokens.insert(actor.to_string(), handle.token);
        Ok(())
    }

    async fn run_suggest_propose(
        &mut self,
        actor: &str,
        data: &ah_scenario_format::SuggestProposeData,
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let token = self
            .participant_tokens
            .get(actor)
            .cloned()
            .with_context(|| format!("{actor} must join a share before suggesting"))?;
        let client = self.harness.participant_client(actor)?;
        let identity = self.grantee_identity(actor);
        let display = self.display_of(actor);
        let resp = client
            .submit_suggestion_via_share(
                &session_id,
                &token,
                &data.input,
                Some(&display),
                &identity,
            )
            .await
            .with_context(|| format!("{actor} submit_suggestion_via_share"))?;
        info!(
            %actor,
            suggestion_id = %resp.suggestion.id,
            auto_approved = resp.auto_approved,
            "submitted proposal over REST"
        );
        ensure!(
            resp.auto_approved == data.expect_auto_approve,
            "suggestPropose auto_approved mismatch: expected {}, got {} \
             (the REAL resolver + org configuration drive this)",
            data.expect_auto_approve,
            resp.auto_approved
        );
        if let Some(id) = &data.id {
            self.proposals.insert(id.clone(), resp.suggestion.id.clone());
        }
        Ok(())
    }

    async fn run_suggest_resolve(
        &mut self,
        actor: &str,
        data: &ah_scenario_format::SuggestResolveData,
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let suggestion_id = self
            .proposals
            .get(&data.proposal)
            .cloned()
            .with_context(|| format!("unknown proposal handle '{}'", data.proposal))?;
        let client = self.harness.participant_client(actor)?;
        match data.decision {
            SuggestDecisionKind::Approve => {
                let resp = client
                    .approve_suggestion(&session_id, &suggestion_id, None)
                    .await
                    .with_context(|| format!("{actor} approve_suggestion"))?;
                ensure!(resp.delivered, "approve did not deliver to the agent");
                let attribution = resp
                    .attribution
                    .as_deref()
                    .context("delivered approval omitted its attribution")?;
                self.expected_delivered_prompt = Some(format!(
                    "{attribution}\n{}",
                    ah_rest_api_contract::escape_participant_framing(&resp.suggestion.body)
                ));
                info!(%actor, attribution = ?resp.attribution, "approved proposal (delivered)");
            }
            SuggestDecisionKind::EditAndApprove => {
                let edited = data
                    .edited_input
                    .as_deref()
                    .context("edit_and_approve requires editedInput")?;
                let resp = client
                    .approve_suggestion(&session_id, &suggestion_id, Some(edited))
                    .await
                    .with_context(|| format!("{actor} edit_and_approve"))?;
                ensure!(resp.delivered, "edit-and-approve did not deliver");
                let attribution = resp
                    .attribution
                    .as_deref()
                    .context("delivered edited approval omitted its attribution")?;
                self.expected_delivered_prompt = Some(format!(
                    "{attribution}\n{}",
                    ah_rest_api_contract::escape_participant_framing(edited)
                ));
                info!(%actor, "edit-and-approved proposal (delivered)");
            }
            SuggestDecisionKind::Dismiss => {
                let resp = client
                    .dismiss_suggestion(&session_id, &suggestion_id, data.reason.as_deref())
                    .await
                    .with_context(|| format!("{actor} dismiss_suggestion"))?;
                ensure!(!resp.delivered, "dismiss must NOT deliver");
                info!(%actor, "dismissed proposal");
            }
        }
        Ok(())
    }

    async fn run_participant_control(
        &mut self,
        actor: &str,
        data: &ah_scenario_format::ParticipantControlData,
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let client = self.harness.participant_client(actor)?;
        // The roster participant id the server assigns is the grantee's ah_user_id.
        let target = self
            .harness
            .participant_identity(&data.participant)
            .map(|i| i.ah_user_id.clone())
            .unwrap_or_else(|| data.participant.clone());
        use ah_scenario_format::ParticipantControlAction;
        match data.action {
            ParticipantControlAction::Remove => {
                client
                    .remove_session_participant(&session_id, &target)
                    .await
                    .with_context(|| format!("{actor} remove_session_participant"))?;
                info!(%actor, %target, "removed participant");
            }
            ParticipantControlAction::Downgrade => {
                let to_mode = data.to_mode.map(share_mode_str);
                client
                    .downgrade_session_participant(&session_id, &target, to_mode)
                    .await
                    .with_context(|| format!("{actor} downgrade_session_participant"))?;
                info!(%actor, %target, "downgraded participant");
            }
        }
        Ok(())
    }

    fn resolve_share_handle(&self, via: Option<&str>, grant: Option<&str>) -> Result<ShareHandle> {
        if let Some(via) = via {
            return self
                .shares
                .get(via)
                .cloned()
                .with_context(|| format!("unknown share handle '{via}'"));
        }
        if let Some(grant) = grant {
            return self
                .shares
                .values()
                .find(|h| h.grant_id == grant)
                .cloned()
                .with_context(|| format!("unknown grant id '{grant}'"));
        }
        bail!("participantJoin requires `via` (share handle) or `grant`")
    }

    // ── Assertions against REAL surfaces ────────────────────────────────────

    async fn run_assertions(&mut self, assert: &ah_scenario_format::AssertionData) -> Result<()> {
        if let Some(suggestions) = &assert.suggestions {
            self.run_suggestions_assertion(suggestions).await?;
        }
        if let Some(roster) = &assert.roster {
            self.run_roster_assertion(roster).await?;
        }
        if let Some(delivered) = &assert.delivered {
            self.run_delivered_assertion(delivered).await?;
        }
        if let Some(audit) = &assert.audit {
            self.run_audit_assertion(audit).await?;
        }
        Ok(())
    }

    async fn run_suggestions_assertion(
        &self,
        expected: &[ah_scenario_format::SuggestionAssertion],
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let owner = self.harness.participant_client(&self.owner_id())?;
        let list = owner
            .list_suggestions(&session_id, Some("all"))
            .await
            .context("list_suggestions")?;
        for want in expected {
            let suggestion = match &want.proposal {
                Some(handle) => {
                    let sid = self
                        .proposals
                        .get(handle)
                        .with_context(|| format!("unknown proposal handle '{handle}'"))?;
                    list.suggestions
                        .iter()
                        .find(|s| &s.id == sid)
                        .with_context(|| format!("proposal '{handle}' not found in list"))?
                }
                None => list.suggestions.first().context("no suggestions returned")?,
            };
            if let Some(status) = &want.status {
                ensure!(
                    suggestion.status.as_str() == status,
                    "suggestion status: expected {status}, got {}",
                    suggestion.status.as_str()
                );
            }
            if let Some(contains) = &want.contains {
                let body = suggestion.edited_body.as_deref().unwrap_or(&suggestion.body);
                ensure!(
                    body.contains(contains),
                    "suggestion body {body:?} missing fragment {contains:?}"
                );
            }
            if let Some(from) = &want.from {
                let want_display = self.display_of(from);
                ensure!(
                    suggestion.suggester_display == want_display
                        || suggestion.suggester_id == want_display
                        || suggestion.suggester_id == *from,
                    "suggestion suggester: expected {from}/{want_display}, got id={} display={}",
                    suggestion.suggester_id,
                    suggestion.suggester_display
                );
            }
        }
        info!("assert.suggestions passed against list_suggestions");
        Ok(())
    }

    async fn run_roster_assertion(
        &self,
        expected: &[ah_scenario_format::RosterAssertion],
    ) -> Result<()> {
        let session_id = self.session_id()?;
        let owner = self.harness.participant_client(&self.owner_id())?;
        let roster =
            owner.session_participants(&session_id).await.context("session_participants")?;
        for want in expected {
            let want_id = self
                .harness
                .participant_identity(&want.id)
                .map(|i| i.ah_user_id.clone())
                .unwrap_or_else(|| want.id.clone());
            let entry = roster
                .participants
                .iter()
                .find(|e| {
                    e.participant.participant_id == want_id
                        || e.participant.ah_user_id.as_deref() == Some(want_id.as_str())
                        || e.participant.display_name == self.display_of(&want.id)
                })
                .with_context(|| {
                    format!(
                        "roster missing participant '{}' (want id {want_id}); roster: {:?}",
                        want.id,
                        roster
                            .participants
                            .iter()
                            .map(|e| &e.participant.participant_id)
                            .collect::<Vec<_>>()
                    )
                })?;
            if let Some(state) = &want.state {
                let got = format!("{:?}", entry.state).to_lowercase();
                ensure!(
                    got.contains(&state.to_lowercase()),
                    "roster state for {}: expected {state}, got {got}",
                    want.id
                );
            }
        }
        info!("assert.roster passed against GET /participants");
        Ok(())
    }

    async fn run_delivered_assertion(
        &self,
        delivered: &ah_scenario_format::DeliveredAssertion,
    ) -> Result<()> {
        let from_display = self.display_of(&delivered.from);
        // The nested attribution the real pipeline frames the delivery with.
        let header_prefix = format!("[from: {from_display} (suggested), approved by");

        // The durable history is written only after the production launcher
        // receives the real ACP response and acknowledges the stable operation.
        let session_id = self.session_id()?;
        let owner = self.owner_id();
        let client = self.harness.participant_client(&owner)?;
        let logs = client
            .get_session_logs(&session_id, None)
            .await
            .context("get_session_logs for delivered assertion")?;
        let combined = logs.items.iter().map(|e| e.message.as_str()).collect::<Vec<_>>().join("\n");
        let expected_prompt = self
            .expected_delivered_prompt
            .as_deref()
            .context("delivered assertion has no approved prompt expectation")?;
        let prompt_trace = std::fs::read_to_string(&self.prompt_trace_path).with_context(|| {
            format!(
                "read mock agent's append-only ACP prompt evidence {}",
                self.prompt_trace_path.display()
            )
        })?;
        let observed_acp_prompts = prompt_trace
            .lines()
            .map(|line| {
                serde_json::from_str::<String>(line).context("decode ACP prompt trace line")
            })
            .collect::<Result<Vec<_>>>()?;
        let exact_delivery_count = observed_acp_prompts
            .iter()
            .filter(|prompt| prompt.as_str() == expected_prompt)
            .count();
        ensure!(
            combined.contains(&header_prefix)
                && delivered.contains.as_deref().is_none_or(|fragment| combined.contains(fragment)),
            "assert.delivered: durable history missing attribution {header_prefix:?} + fragment {:?}. Logs: {combined:?}",
            delivered.contains,
        );
        ensure!(
            exact_delivery_count == 1,
            "assert.delivered: expected exact ACP prompt once, observed {exact_delivery_count}. Expected: {expected_prompt:?}. Trace: {observed_acp_prompts:?}",
        );
        info!("assert.delivered passed against exact-once ACP trace and durable history");
        Ok(())
    }

    async fn run_audit_assertion(
        &self,
        expected: &[ah_scenario_format::AuditAssertion],
    ) -> Result<()> {
        let records =
            self.harness.session_audit_records().await.context("read REAL audit records")?;
        for want in expected {
            let found = records.iter().any(|r| {
                let path_matches = r.path.contains(&want.action);
                let actor_matches = match &want.actor {
                    None => true,
                    Some(actor) => {
                        let want_uid = self
                            .harness
                            .participant_identity(actor)
                            .map(|i| i.ah_user_id.clone())
                            .unwrap_or_else(|| actor.clone());
                        r.details
                            .as_ref()
                            .map(|d| audit_detail_mentions(d, &want_uid))
                            .unwrap_or(false)
                    }
                };
                path_matches && actor_matches
            });
            ensure!(
                found,
                "assert.audit: no audit record matching action '{}' actor {:?}; records: {:?}",
                want.action,
                want.actor,
                records.iter().map(|r| (&r.path, &r.details)).collect::<Vec<_>>()
            );
        }
        info!("assert.audit passed against the REAL AuditEventStore");
        Ok(())
    }
}

/// Whether an audit detail JSON mentions the given user id in any of the
/// attribution fields (`actor`/`approver`/`originator`).
fn audit_detail_mentions(details: &serde_json::Value, user_id: &str) -> bool {
    for key in ["actor", "approver", "originator"] {
        if details.get(key).and_then(|v| v.as_str()) == Some(user_id) {
            return true;
        }
    }
    // Fall back to a substring search over the serialized detail.
    details.to_string().contains(user_id)
}

fn map_share_mode(mode: ShareGrantMode) -> ShareMode {
    match mode {
        ShareGrantMode::View => ShareMode::View,
        ShareGrantMode::Suggest => ShareMode::Suggest,
        ShareGrantMode::Drive => ShareMode::Drive,
    }
}

fn share_mode_str(mode: ShareGrantMode) -> &'static str {
    match mode {
        ShareGrantMode::View => "view",
        ShareGrantMode::Suggest => "suggest",
        ShareGrantMode::Drive => "drive",
    }
}

fn input_text(input: &ah_scenario_format::InputContent) -> String {
    use ah_scenario_format::InputContent;
    match input {
        InputContent::Text(t) => t.clone(),
        InputContent::Rich(_) => "".to_string(),
    }
}

/// Find the (index, text) of the first `userInputs` entry — used as the launch
/// prompt so the session boots with the owner's kickoff.
fn first_user_input(scenario: &Scenario) -> Option<(usize, String)> {
    for (idx, tagged) in scenario.timeline.iter().enumerate() {
        if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
            if let Some(entry) = user_inputs.first() {
                return Some((idx, input_text(&entry.input)));
            }
        }
    }
    None
}

// ── org configuration generation (CFG4) ──────────────────────────────────────

/// Map a scenario `orgRole` name to its `[[org.roles]].grants` set. A role that
/// holds `task.steer` (or `*`) resolves to Operator (drive authority); one that
/// does not is suggest-capped (Viewer).
fn role_grants(role: &str) -> Vec<&'static str> {
    match role {
        "founder" => vec!["*"],
        "manager" => vec![
            "task.create",
            "product.decision",
            "publication.approve",
            "feedback.answer",
        ],
        "contributor" => vec!["task.create", "task.steer", "feedback.answer"],
        // A reviewer/collaborator WITHOUT task.steer: capped to suggest.
        "reviewer" | "collaborator" => vec!["task.create", "feedback.answer"],
        _ => vec!["task.create"],
    }
}

/// Build the org roster as the org/team config fragment **document**
/// (`{"org": {…}}`, the CFG4 replacement for the standalone `org.toml`) from the
/// scenario's participants + their org roles. This is written into the server DB
/// as the `org` fragment; the resolver merges it and derives authority from it.
fn build_org_fragment_document(scenario: &Scenario) -> Result<serde_json::Value> {
    // Distinct roles actually referenced.
    let mut roles: Vec<String> = Vec::new();
    for p in &scenario.participants {
        if let Some(role) = &p.org_role {
            if !roles.contains(role) {
                roles.push(role.clone());
            }
        }
    }
    ensure!(
        !roles.is_empty(),
        "no participant declared an orgRole — the org config would grant nobody authority"
    );

    let roles_json: Vec<serde_json::Value> = roles
        .iter()
        .map(|role| serde_json::json!({ "id": role, "grants": role_grants(role) }))
        .collect();

    let people_json: Vec<serde_json::Value> = scenario
        .participants
        .iter()
        .filter_map(|p| {
            let role = p.org_role.as_ref()?;
            let ah_user_id = p.ah_user_id.clone().unwrap_or_else(|| p.id.clone());
            let display = p.display_name.clone().unwrap_or_else(|| p.id.clone());
            Some(serde_json::json!({
                "id": p.id,
                "name": display,
                "roles": [role],
                // Config kebab-case key (`ah-user-ids`).
                "ah-user-ids": [ah_user_id],
            }))
        })
        .collect();

    Ok(serde_json::json!({
        "org": {
            "name": "Agent Harbor E2E Org",
            "roles": roles_json,
            "people": people_json,
        }
    }))
}

/// Seed a minimal git repo (mirrors `rest_workspace_modes::init_git_repo`) as the
/// session workspace. CFG4: no org file is committed — the org roster lives as a
/// config fragment in the server DB.
fn init_git_repo(path: &Path) -> Result<()> {
    run_git(path, &["init"])?;
    run_git(path, &["config", "user.email", "e2e@test.local"])?;
    run_git(path, &["config", "user.name", "E2E Test"])?;
    run_git(path, &["config", "commit.gpgsign", "false"])?;
    std::fs::write(path.join("README.md"), "# Multi-participant E2E\n").context("write README")?;
    run_git(path, &["add", "."])?;
    run_git(path, &["commit", "-m", "Seed workspace"])?;
    Ok(())
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run git {args:?}"))?;
    if !out.status.success() {
        return Err(anyhow!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}
