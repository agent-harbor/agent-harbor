// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's side of a supervised launch (Agent Session Supervision §3.2,
//! operator decisions 2026-11-25 and 2026-11-26; milestone M4, deliverable 1).
//!
//! A front-end asks the daemon to launch a session over its control socket
//! (`ControlRequest::LaunchSupervisedSession`, served by `ah-server`); this
//! module is what the daemon then does. It builds no launch machinery of its
//! own:
//!
//! 1. The task is created in process through the body of
//!    `POST /api/v1/tasks` ([`crate::handlers::tasks::create_task_from_body`]),
//!    as a schedule occurrence is, with the request's `control_command_id` as
//!    the task's idempotency key. So a retry, from the same connection or after
//!    a daemon restart, returns the task the first attempt created instead of
//!    creating a second one.
//! 2. The task executor starts its session through its managed launch
//!    (`executor/managed_launch.rs`): it commits the obligation and capsule
//!    before the spawn (§3.1 rule 4), consumes the launch fence, spawns and
//!    owns the runner, hands the runner the fence's execution epoch and the
//!    `[supervision]` settings, and publishes the runner's verified process
//!    identity (§3.1 rule 5).
//! 3. This module waits for that publication: it answers once the session's
//!    obligation is `live` with an identity (§3.2 rule 4), or with why it is
//!    not.
//!
//! **Callers.** The user's own processes launch under the user's authority. A
//! sandboxed process launches a sub-session only under its parent's
//! authority: it must name the parent (`parentSessionId`), and it must be a
//! descendant of that session's live runner, which the kernel says
//! ([`ah_session_supervision::launch_authority`]). The sub-session inherits the
//! parent's organization and sandbox, and may not name any field that would
//! widen what the parent was granted (SS-13: any change is an expansion).
//!
//! **Where no identity can be verified** (macOS and Windows until M4m and M4w)
//! nothing is launched: what the daemon should answer there is open question 1
//! of the plan (M4 BLOCKED), and until it is decided the supervised path does
//! not exist on those platforms, as before.

use std::time::{Duration, Instant};

use ah_core::supervised_launch_wire::{
    CODE_AMBIGUOUS, CODE_IDENTITY_UNVERIFIABLE, CODE_INVALID_REQUEST, CODE_REFUSED,
    CODE_UNAUTHORIZED, SupervisedLaunchRefusal, SupervisedLaunchReply, SupervisedLaunchRequest,
    SupervisedLaunchResult, SupervisedSessionHandle,
};
use ah_local_db::{SessionObligationStore, StartPhase, TeamContext, TenantContext, TenantId};
use ah_rest_api_contract::{CreateTaskRequest, LaunchCaller, LaunchCallerKind};

use crate::admission::TaskLaunchOrigin;
use crate::config::DeploymentMode;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// How long a launch may take to become live before the daemon answers that
/// it cannot say (the workspace allocation and the capability probe run
/// first).
pub const DEFAULT_LIVE_TIMEOUT: Duration = Duration::from_secs(180);

/// How often the obligation is read while the launch proceeds.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Who asks for a launch, as the control socket's kernel attestation of the
/// peer says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisedLaunchCaller {
    /// A process of the user, attested outside every sandbox: the user's own
    /// authority.
    User,
    /// A process the kernel places inside a sandbox, with its pid: an agent,
    /// which may launch only a sub-session of the session it runs in.
    SandboxedProcess {
        /// The caller's pid, from the socket's peer credentials.
        pid: u32,
    },
}

/// The daemon's supervised launch; see the [module docs](self).
#[derive(Clone)]
pub struct SupervisedLaunchService {
    state: AppState,
    live_timeout: Duration,
}

impl SupervisedLaunchService {
    /// The service over the daemon's REST state `state`.
    #[must_use]
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            live_timeout: DEFAULT_LIVE_TIMEOUT,
        }
    }

    /// The same service, waiting at most `timeout` for a launch to become
    /// live.
    #[must_use]
    pub fn with_live_timeout(mut self, timeout: Duration) -> Self {
        self.live_timeout = timeout;
        self
    }

    /// Launch `request` for `caller` under the stable id `control_command_id`
    /// (already validated), and answer once the agent is live.
    pub async fn launch(
        &self,
        control_command_id: &str,
        request: SupervisedLaunchRequest,
        caller: SupervisedLaunchCaller,
    ) -> SupervisedLaunchResult {
        if !cfg!(target_os = "linux") {
            return Err(SupervisedLaunchRefusal::new(
                CODE_IDENTITY_UNVERIFIABLE,
                "this daemon cannot verify a launched agent's process identity on this \
                 platform (Agent Session Supervision §3.1 rule 5); a supervised launch is not \
                 available here",
            ));
        }
        if self.state.config.deployment_mode == DeploymentMode::MultiTenant {
            return Err(SupervisedLaunchRefusal::new(
                CODE_REFUSED,
                "a supervised launch is served by a user's own daemon, not a multi-tenant server",
            ));
        }
        let mut task = request.task;
        if crate::fleet_upstream::requested_server(&task.labels).is_some() {
            return Err(SupervisedLaunchRefusal::new(
                CODE_INVALID_REQUEST,
                "a supervised launch runs on this host; the task names a connected server",
            ));
        }
        // The reply names one session (§3.2 rule 7), so the request must make
        // exactly one; a fan-out is refused before anything is created.
        if let Err(why) = one_session(&task) {
            return Err(SupervisedLaunchRefusal::new(CODE_INVALID_REQUEST, why));
        }
        let (tenant, origin) = match caller {
            SupervisedLaunchCaller::User => (
                TenantContext::default(),
                TaskLaunchOrigin {
                    caller: LaunchCaller {
                        kind: LaunchCallerKind::Manual,
                        reference: Some(format!("supervised-launch:{control_command_id}")),
                    },
                    idempotency_key: Some(idempotency_key(control_command_id)),
                    schedule_timeout_secs: None,
                    binding: None,
                    // The control socket names no person.
                    authority: crate::sudo_authority::LaunchAuthority::Unidentified,
                },
            ),
            SupervisedLaunchCaller::SandboxedProcess { pid } => {
                let parent = self.parent_authority(pid, &mut task).await?;
                let authority =
                    crate::sudo_authority::LaunchAuthority::session(parent.session_id.clone());
                (
                    parent.tenant,
                    TaskLaunchOrigin {
                        caller: LaunchCaller {
                            kind: LaunchCallerKind::SubSession,
                            reference: Some(parent.session_id),
                        },
                        idempotency_key: Some(idempotency_key(control_command_id)),
                        schedule_timeout_secs: None,
                        binding: None,
                        authority,
                    },
                )
            }
        };
        let parent_session_id = match caller {
            SupervisedLaunchCaller::User => None,
            SupervisedLaunchCaller::SandboxedProcess { .. } => task.parent_session_id.clone(),
        };
        let body = serde_json::to_vec(&task).map_err(|error| {
            SupervisedLaunchRefusal::new(CODE_INVALID_REQUEST, format!("encode the task: {error}"))
        })?;
        // A per-user daemon acts as the local owner, as a schedule occurrence
        // does on a single-user deployment.
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: Some("owner".to_string()),
        };
        let team = TeamContext::new(tenant.clone(), None);
        let (_, response) = crate::handlers::tasks::create_task_from_body(
            self.state.clone(),
            tenant.clone(),
            team,
            principal,
            &body,
            origin,
        )
        .await
        // A task that was not created started nothing, so it is `refused`
        // with the reason. That includes a one-off provider key under a
        // locked vault: the creation checks the vault before the task row is
        // written (REST answers that `423 Locked`), with the message asking
        // the owner to unlock the vault (§3.1 rule 3;
        // `crate::session_credentials::locked_vault_refusal`).
        .map_err(|error| {
            SupervisedLaunchRefusal::new(CODE_REFUSED, format!("the task was not created: {error}"))
        })?;
        let session_id = match response.session_ids.as_slice() {
            [session_id] => session_id.clone(),
            [] => {
                return Err(SupervisedLaunchRefusal::new(
                    CODE_REFUSED,
                    format!("task {} created no session", response.task_id),
                ));
            }
            // `one_session` refused every request that names more than one
            // session, so a task with several was made some other way: its
            // sessions started, and none of them is this launch's to answer
            // for. Whether they run is reconciliation's to say.
            [session_id, ..] => {
                return Err(SupervisedLaunchRefusal::new(
                    CODE_AMBIGUOUS,
                    format!(
                        "task {} created {} sessions for a launch of one",
                        response.task_id,
                        response.session_ids.len()
                    ),
                )
                .for_session(session_id.clone()));
            }
        };
        let (execution_epoch, _) = self
            .wait_until_live(&tenant, &session_id)
            .await
            .map_err(|refusal| refusal.for_session(session_id.clone()))?;
        Ok(SupervisedLaunchReply {
            task_id: response.task_id,
            handle: SupervisedSessionHandle::for_session(&session_id),
            session_id,
            execution_epoch,
            parent_session_id,
        })
    }

    /// Wait until the obligation of `session_id` is `live` with a published
    /// identity, returning its epoch and pid. A session that ends first, or a
    /// launch that does not become live in time, is refused: `refused` when
    /// no launch fence was consumed, `ambiguous` once one was (§3.1 rule 4).
    async fn wait_until_live(
        &self,
        tenant: &TenantContext,
        session_id: &str,
    ) -> Result<(u64, Option<i64>), SupervisedLaunchRefusal> {
        let obligations = SessionObligationStore::for_database(self.state.db.as_ref(), tenant);
        let deadline = Instant::now() + self.live_timeout;
        loop {
            let obligation = obligations.get(session_id).await.map_err(|error| {
                SupervisedLaunchRefusal::new(
                    CODE_AMBIGUOUS,
                    format!("the session's obligation cannot be read: {error}"),
                )
            })?;
            if let Some(obligation) = &obligation {
                if obligation.start_phase == StartPhase::Live {
                    if let Some(identity) = &obligation.execution_identity {
                        return Ok((obligation.execution_epoch, identity.process_id));
                    }
                }
            }
            // The fence is consumed on the way to `launching`; an obligation
            // `live` without an identity is past it too.
            let fence_consumed = obligation.as_ref().is_some_and(|obligation| {
                matches!(
                    obligation.start_phase,
                    StartPhase::Launching | StartPhase::Live
                )
            });
            if let Some(status) = self.session_status(session_id).await {
                if status.is_terminal() {
                    let code = if fence_consumed {
                        CODE_AMBIGUOUS
                    } else {
                        CODE_REFUSED
                    };
                    return Err(SupervisedLaunchRefusal::new(
                        code,
                        format!("the session ended ({status:?}) before its agent was live"),
                    ));
                }
            }
            if Instant::now() >= deadline {
                return Err(SupervisedLaunchRefusal::new(
                    CODE_AMBIGUOUS,
                    format!(
                        "the agent had no verified process identity after {} s; the daemon does \
                         not launch it again, and reconciliation decides whether it runs",
                        self.live_timeout.as_secs()
                    ),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn session_status(
        &self,
        session_id: &str,
    ) -> Option<ah_rest_api_contract::SessionStatus> {
        self.state
            .session_store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .map(|session| session.session.status)
    }

    /// The parent a sandboxed caller launches under: the session it names,
    /// whose live runner the caller descends from. Constrains `task` to the
    /// parent's authority.
    async fn parent_authority(
        &self,
        pid: u32,
        task: &mut CreateTaskRequest,
    ) -> Result<ParentAuthority, SupervisedLaunchRefusal> {
        let unauthorized = |why: String| SupervisedLaunchRefusal::new(CODE_UNAUTHORIZED, why);
        let parent_id = task.parent_session_id.clone().ok_or_else(|| {
            unauthorized(
                "a sandboxed process launches only a sub-session, and names its parent \
                 (parentSessionId)"
                    .to_string(),
            )
        })?;
        let parent = self
            .state
            .session_store
            .get_session(&parent_id)
            .await
            .map_err(|error| unauthorized(format!("the parent session cannot be read: {error}")))?
            .ok_or_else(|| unauthorized(format!("no session {parent_id}")))?;
        let tenant = match parent.session.org_id.as_deref() {
            Some(org) => TenantContext::new(
                TenantId::new(org)
                    .map_err(|error| unauthorized(format!("the parent's org: {error}")))?,
            ),
            None => TenantContext::default(),
        };
        let obligation = SessionObligationStore::for_database(self.state.db.as_ref(), &tenant)
            .get(&parent_id)
            .await
            .map_err(|error| unauthorized(format!("the parent's obligation: {error}")))?
            .ok_or_else(|| unauthorized(format!("session {parent_id} is not supervised")))?;
        let identity = obligation
            .execution_identity
            .filter(|_| obligation.start_phase == StartPhase::Live)
            .ok_or_else(|| unauthorized(format!("session {parent_id} has no live runner")))?;
        #[cfg(target_os = "linux")]
        let descends =
            ah_session_supervision::launch_authority::process_descends_from(pid, &identity);
        #[cfg(not(target_os = "linux"))]
        let descends: Result<bool, String> = {
            let _ = (pid, &identity);
            Err("no process ancestry can be verified on this platform".to_string())
        };
        match descends {
            Ok(true) => {}
            Ok(false) => {
                return Err(unauthorized(format!(
                    "the caller is not inside the tree of session {parent_id}"
                )));
            }
            Err(why) => return Err(unauthorized(why)),
        }
        inherit_parent_authority(task, &ParentGrant::of(&parent.session)).map_err(|why| {
            unauthorized(format!(
                "a sub-session of {parent_id} runs under its parent's authority: {why}"
            ))
        })?;
        Ok(ParentAuthority {
            session_id: parent_id,
            tenant,
        })
    }
}

struct ParentAuthority {
    session_id: String,
    tenant: TenantContext,
}

/// The task's idempotency key for a launch whose stable id is `id`.
fn idempotency_key(id: &str) -> String {
    format!("supervised-launch:{id}")
}

/// Whether `task` makes exactly one session: one agent, launched once. The
/// reply of a supervised launch names one session (§3.2 rule 7), so a
/// fan-out, or a task that leaves the agent to defaults, is refused before
/// anything is created.
fn one_session(task: &CreateTaskRequest) -> Result<(), String> {
    match task.agents.as_slice() {
        [agent] if agent.count == 1 => Ok(()),
        [agent] => Err(format!(
            "a supervised launch starts one session; the agent asks for {}",
            agent.count
        )),
        agents => Err(format!(
            "a supervised launch names exactly one agent; the task names {}",
            agents.len()
        )),
    }
}

/// The top-level fields of a `CreateTaskRequest` (by their wire names) a
/// sub-session may set, each checked below. Every other field grants, widens
/// or redirects authority (confinement, privilege, credentials, tools,
/// network, files read into the context, delivery, placement, budget), and a
/// value cannot be told a narrowing from a widening (SS-13), so any value of
/// any other field is refused. It is an allow-list so that a field added to
/// the contract later is refused until someone decides it is safe here.
const SUB_SESSION_FIELDS: &[&str] = &[
    "prompt",
    "agents",
    "output",
    "parentSessionId",
    "repo",
    "runtime",
    "workspace_path",
    "working_copy_mode",
];

/// What a parent session was granted that its sub-session inherits, as the
/// session record keeps it.
struct ParentGrant {
    runtime: ah_rest_api_contract::RuntimeConfig,
    /// The parent's workspace (its working copy's mount path).
    workspace: String,
    sandbox: Option<ah_rest_api_contract::SandboxConfig>,
    allowed_tools: Option<Vec<String>>,
    llm_provider: Option<ah_rest_api_contract::LlmProviderConfig>,
}

impl ParentGrant {
    fn of(session: &ah_rest_api_contract::Session) -> Self {
        Self {
            runtime: session.runtime.clone(),
            workspace: session.workspace.mount_path.trim().to_string(),
            sandbox: session.sandbox.clone(),
            allowed_tools: session.allowed_tools.clone(),
            llm_provider: session.llm_provider.clone(),
        }
    }
}

/// Constrain `task`, a sub-session's request, to the authority of `parent`:
/// refuse every field outside [`SUB_SESSION_FIELDS`], an agent with a launch
/// command or settings of its own, a repository to fetch, and a runtime or
/// workspace other than the parent's; then give the task the parent's
/// sandbox, tool allow-list and model provider, which it may not name itself.
///
/// The parent's sandbox must be recorded: a sandboxed caller whose parent
/// session records none cannot be given a confinement at least as strict as
/// its own, so it is refused.
fn inherit_parent_authority(
    task: &mut CreateTaskRequest,
    parent: &ParentGrant,
) -> Result<(), String> {
    let wire = serde_json::to_value(&*task).map_err(|error| format!("encode the task: {error}"))?;
    if let Some(object) = wire.as_object() {
        if let Some((field, _)) = object
            .iter()
            .filter(|(_, value)| !is_unset(value))
            .find(|(field, _)| !SUB_SESSION_FIELDS.contains(&field.as_str()))
        {
            return Err(format!("it may not set `{field}`"));
        }
    }
    for agent in &task.agents {
        if agent.acp_stdio_launch_command.is_some() {
            return Err("it may not name an agent launch command".to_string());
        }
        if !agent.settings.is_empty() {
            return Err("it may not set agent settings".to_string());
        }
        if agent.tier.is_some() {
            return Err("it may not name an agent tier".to_string());
        }
    }
    if task.repo.mode != ah_rest_api_contract::RepoMode::None
        || task.repo.url.is_some()
        || task.repo.branch.is_some()
        || task.repo.commit.is_some()
    {
        return Err(
            "it may not fetch a repository; it works in its parent's workspace".to_string(),
        );
    }
    if task.runtime != parent.runtime {
        return Err("it runs in its parent's runtime".to_string());
    }
    let parent_workspace = parent.workspace.as_str();
    if parent_workspace.is_empty() {
        return Err("the parent records no workspace".to_string());
    }
    if let Some(asked) = task.workspace_path.as_deref() {
        // Compared after resolving links: a link inside the parent's
        // workspace must not lead the sub-session out of it.
        let resolve = |path: &str| {
            std::fs::canonicalize(path).map_err(|error| format!("resolve {path}: {error}"))
        };
        if resolve(asked)? != resolve(parent_workspace)? {
            return Err(format!(
                "it works in its parent's workspace {parent_workspace}, not {asked}"
            ));
        }
    }
    task.workspace_path = Some(parent_workspace.to_string());
    let Some(sandbox) = parent.sandbox.clone() else {
        return Err("the parent records no sandbox for the sub-session to inherit".to_string());
    };
    // Inherited, not chosen: the sub-session is confined at least as the
    // agent that asked for it.
    task.sandbox = Some(sandbox);
    task.allowed_tools = parent.allowed_tools.clone();
    task.llm_provider = parent.llm_provider.clone();
    Ok(())
}

/// Whether a field's wire value leaves the field at its default: absent,
/// `null`, `false`, or an empty list, map or string.
fn is_unset(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(set) => !set,
        serde_json::Value::Array(items) => items.is_empty(),
        serde_json::Value::Object(fields) => fields.is_empty(),
        serde_json::Value::String(text) => text.is_empty(),
        serde_json::Value::Number(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The task `ah <agent> --supervised` sends
    /// (`ah_server::supervised_launch::direct_launch_task`), for one agent in
    /// `workspace`, naming `parent`.
    fn sub_session_task(workspace: &std::path::Path, parent: &str) -> CreateTaskRequest {
        serde_json::from_value(serde_json::json!({
            "prompt": "p",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" },
                "model": "",
                "count": 1,
            }],
            "output": { "format": "text", "flavor": "native" },
            "workspace_path": workspace.to_string_lossy(),
            "working_copy_mode": "in_place",
            "parentSessionId": parent,
        }))
        .expect("a sub-session task")
    }

    fn parent_in(workspace: &std::path::Path) -> ParentGrant {
        ParentGrant {
            runtime: serde_json::from_value(serde_json::json!({ "type": "local" })).unwrap(),
            workspace: workspace.to_string_lossy().into_owned(),
            sandbox: Some(ah_rest_api_contract::SandboxConfig {
                allow_network: Some(false),
                ..Default::default()
            }),
            allowed_tools: Some(vec!["Read".to_string()]),
            llm_provider: None,
        }
    }

    /// A sub-session may set only the fields of the allow-list, in its
    /// parent's runtime and workspace; it inherits the parent's sandbox and
    /// tool allow-list; any other field, an agent command or settings, a
    /// repository, another workspace (also through a link) and a parent with
    /// no recorded sandbox are refused.
    #[test]
    fn test_session_supervision_a_sub_session_may_not_widen_its_parents_authority() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let workspace = root.path().join("parent");
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let parent = parent_in(&workspace);

        let mut task = sub_session_task(&workspace, "s-parent");
        inherit_parent_authority(&mut task, &parent).expect("the launcher's own task");
        assert_eq!(task.sandbox, parent.sandbox);
        assert_eq!(task.allowed_tools, parent.allowed_tools);

        let refused = |edit: &dyn Fn(&mut CreateTaskRequest), parent: &ParentGrant| {
            let mut task = sub_session_task(&workspace, "s-parent");
            edit(&mut task);
            inherit_parent_authority(&mut task, parent).expect_err("a widening is refused")
        };
        let why = refused(
            &|task| task.allowed_tools = Some(vec!["Bash".into()]),
            &parent,
        );
        assert!(why.contains("allowedTools"), "{why}");
        let why = refused(&|task| task.allow_desktop_sharing = true, &parent);
        assert!(why.contains("allowDesktopSharing"), "{why}");
        let why = refused(
            &|task| task.context_files = Some(vec!["/etc/shadow".into()]),
            &parent,
        );
        assert!(why.contains("context"), "{why}");
        let why = refused(
            &|task| {
                task.labels.insert("team".into(), "x".into());
            },
            &parent,
        );
        assert!(why.contains("labels"), "{why}");
        let why = refused(
            &|task| {
                task.agents[0].settings.insert("flag".into(), serde_json::json!(true));
            },
            &parent,
        );
        assert!(why.contains("settings"), "{why}");
        let why = refused(
            &|task| task.repo.mode = ah_rest_api_contract::RepoMode::Git,
            &parent,
        );
        assert!(why.contains("repository"), "{why}");
        let why = refused(
            &|task| task.workspace_path = Some(elsewhere.to_string_lossy().into_owned()),
            &parent,
        );
        assert!(why.contains("workspace"), "{why}");
        #[cfg(unix)]
        {
            let link = workspace.join("out");
            std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
            let why = refused(
                &|task| task.workspace_path = Some(link.to_string_lossy().into_owned()),
                &parent,
            );
            assert!(why.contains("workspace"), "{why}");
        }
        let unsandboxed = ParentGrant {
            sandbox: None,
            ..parent_in(&workspace)
        };
        let why = refused(&|_| {}, &unsandboxed);
        assert!(why.contains("sandbox"), "{why}");
    }

    /// Task-Completion-Criteria.md TCC-AREQ9: an agent cannot declare
    /// completion criteria for the sub-session it launches through this
    /// socket. Its task's fields are an allow-list that does not include
    /// them, so a validator (which would run outside the sandbox) is refused
    /// with the rest; task admission refuses a validator for a sub-session
    /// again (`completion_criteria::admit_validator_caller`).
    #[test]
    fn test_tcc_a_sandboxed_caller_cannot_declare_completion_criteria() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let parent = parent_in(root.path());
        for criteria in [
            serde_json::json!({ "requiredPaths": ["out"], "validator": { "argv": ["/bin/sh"] } }),
            serde_json::json!({ "requiredPaths": ["out"] }),
        ] {
            let mut task = sub_session_task(root.path(), "s-parent");
            task.completion_criteria = Some(serde_json::from_value(criteria).expect("criteria"));
            let why = inherit_parent_authority(&mut task, &parent)
                .expect_err("a sub-session names no completion criteria");
            assert!(why.contains("completionCriteria"), "{why}");
        }
    }

    /// The reply names one session, so a request for several, or for none
    /// named, is refused before anything is created.
    #[test]
    fn test_session_supervision_a_supervised_launch_is_one_session() {
        let workspace = std::path::Path::new("/w");
        let task = sub_session_task(workspace, "s");
        assert_eq!(one_session(&task), Ok(()));
        let mut fan_out = sub_session_task(workspace, "s");
        fan_out.agents[0].count = 2;
        assert!(one_session(&fan_out).is_err());
        let mut none = sub_session_task(workspace, "s");
        none.agents.clear();
        assert!(one_session(&none).is_err());
    }

    /// Agent Session Supervision §3.1 rule 3 and §3.2 "Request and reply":
    /// a supervised launch whose task carries a one-off provider key, on a
    /// daemon whose vault does not unlock, is answered `refused` (a code
    /// that started nothing) with the message asking the owner to unlock the
    /// vault, and leaves no session and no obligation behind. The daemon's
    /// state is the production one (`DefaultServerDependencies`) over an
    /// in-memory database, its session store keeping credentials in a real
    /// vault in a temporary directory, opened with the wrong passphrase.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_session_supervision_a_one_off_key_launch_under_a_locked_vault_is_refused() {
        const KEY: &str = "sk-supervised-one-off-3f1e9a77c2";
        let vault_dir = tempfile::tempdir().expect("tempdir");
        let mut vault = ah_vault::Vault::open(vault_dir.path());
        vault.create("the-vault-pass").expect("create the vault");
        vault.lock();
        let locked: crate::session_credentials::SharedSessionCredentials =
            std::sync::Arc::new(crate::session_credentials::VaultSessionCredentials::new(
                vault_dir.path().to_path_buf(),
                Some("not-the-vault-pass".to_string()),
            ));
        let config = crate::config::ServerConfig {
            session_credentials: Some(locked.clone()),
            ..crate::config::ServerConfig::default()
        };
        let (state, aborts) = crate::dependencies::DefaultServerDependencies::new(config)
            .await
            .expect("the daemon's state")
            .into_state_with_abort_handles();
        let workspace = tempfile::tempdir().expect("tempdir");
        let task: CreateTaskRequest = serde_json::from_value(serde_json::json!({
            "prompt": "p",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" },
                "model": "",
                "count": 1,
            }],
            "output": { "format": "text", "flavor": "native" },
            "workspace_path": workspace.path().to_string_lossy(),
            "working_copy_mode": "in_place",
            "llmProvider": { "baseUrl": "http://127.0.0.1:9/v1", "apiKey": KEY },
        }))
        .expect("a task");

        let refusal = SupervisedLaunchService::new(state.clone())
            .with_live_timeout(Duration::from_secs(5))
            .launch(
                "one-off-key-locked-vault",
                SupervisedLaunchRequest { task },
                SupervisedLaunchCaller::User,
            )
            .await
            .expect_err("a launch with a one-off key under a locked vault is refused");
        for aborted in aborts {
            aborted.abort();
        }
        assert_eq!(refusal.code, CODE_REFUSED, "{refusal:?}");
        assert!(
            refusal.message.contains("the vault is locked") && refusal.message.contains("unlock"),
            "the refusal asks the owner to unlock the vault: {}",
            refusal.message
        );
        assert!(
            !refusal.message.contains(KEY),
            "the refusal holds no secret"
        );
        assert!(
            state
                .session_store
                .list_sessions(&Default::default())
                .await
                .expect("sessions")
                .is_empty(),
            "no session"
        );
        let obligations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_obligations")
            .fetch_one(state.db.pool())
            .await
            .expect("count obligations");
        assert_eq!(obligations, 0, "no obligation");
        assert_eq!(locked.held_sessions(), Ok(Vec::new()), "no vault entry");
    }

    #[test]
    fn the_idempotency_key_names_the_launch() {
        assert_eq!(idempotency_key("cli:1"), "supervised-launch:cli:1");
    }
}
