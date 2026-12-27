// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The REST executor's first-launch boundary into Agent Session Supervision
//! (`specs/Agent-Session-Supervision.md` SS-1, section 3 and section 3.1).
//!
//! [`TaskExecutor::spawn_managed_agent`] is the only way `start_task_inner`
//! starts an agent launcher. Before the process exists it
//!
//! 1. probes the agent binary or backend the launch will run and records the
//!    capability the recovery registry selects from that probe (section 6,
//!    SS-7), chooses the native session id the agent will run under when
//!    the selected entry lets AH fix it at launch (SS-17: Claude Code's
//!    `--session-id <uuid>`, passed after the launcher's `--`), then projects
//!    the launch to a secret-free capsule (argv with sensitive options
//!    dropped and the prompt replaced by its digest, environment *names*
//!    only, and a one-off provider key as the `vault://` reference to the
//!    session's vault entry, section 3.1 rule 3),
//! 2. commits the obligation, naming that native session id, and capsule,
//!    and pins the runtime payload the capsule names,
//! 3. commits the allocation fence and the `allocated` phase,
//! 4. attests an independently re-prepared command against the committed
//!    capsule, and
//! 5. consumes the one-shot launch fence in the same step that spawns,
//!
//! and after the spawn it publishes the started process's stable identity,
//! moving the obligation to `live`.
//!
//! A launch that allocates its own workspace (`ah branch create`) cannot know
//! its working directory, and so its capsule, before the workspace exists, yet
//! SS-1 requires the obligation to be durable before any allocation.
//! [`TaskExecutor::commit_workspace_intent`] therefore commits the obligation
//! first, naming the branch the workspace will be created as (the id is
//! derived from the session, so the allocator and every retry agree on it),
//! with a provisional capsule; step 2 above then replaces that capsule with the
//! final one (`SessionObligationStore::bind_launch_capsule`) instead of
//! admitting a second obligation. A failure at or after step 5 leaves the
//! consumed, outstanding fence for reconciliation; this module never retries a
//! spawn and never fabricates an identity. A resumed relaunch is a recovery
//! attempt under a recovery claim (specs section 4) and does not pass through
//! here: it is owned by milestone M5.

use std::collections::BTreeMap;

use ah_domain_types::AhrImportMode;
use ah_recovery_capability::Backend;
use ah_session_supervision::{
    AdmissionCapability, CanonicalLaunchIntent, CanonicalLaunchPolicyInputs,
    ManagedLaunchCoordinator, PreparedLaunchAttestation, WORKSPACE_BOUND, WORKSPACE_PROVISIONAL,
    admission_capability, capsule_is_provisional, environment_key_allowlist, integration_kind,
    local_executor_id, prompt_placeholder, redact_launch_arguments,
    resolve_managed_runtime_for_executable,
};

use super::*;

/// The component name the runtime payload of a REST-launched session is
/// pinned under.
const RUNTIME_COMPONENT: &str = "ah-runtime";

/// Everything the REST executor hands the launcher process, kept together so
/// the capsule projection and the spawn are computed from the same values.
///
/// It owns its values: the spawn runs in a task that outlives the future that
/// started the launch (`TaskExecutor::start_task_inner`).
pub(super) struct ManagedSpawn {
    pub session: Session,
    pub task_id: Option<String>,
    pub agent_type: String,
    pub model: String,
    pub prompt: String,
    pub working_copy_mode: WorkingCopyMode,
    pub workspace: PathBuf,
    pub task_manager_socket: PathBuf,
    pub session_socket: PathBuf,
    pub env_vars: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub extra_cli_args: Vec<String>,
    pub headless: bool,
    /// What the launch is handed on a descriptor when it needs it (the vault
    /// passphrase, the platform token: `ah_proc_contain::launch_secrets`). Only
    /// the spawn reads it: the capsule's projection, the launch intent and the
    /// attestation are built from the other fields, so no secret value is
    /// committed, compared or logged.
    pub secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
    /// The capsule's references to the credentials the launch's environment
    /// holds by value: the `vault://` reference to the one-off LLM key held
    /// for the session, when one is
    /// (`SessionStore::session_llm_credential_reference`; section 3.1 rule
    /// 3). The value itself reaches the launch through `env_vars` only.
    pub credential_references: Vec<String>,
}

/// Why a managed launch did not produce a handle, and what that means for the
/// caller.
#[derive(Debug)]
pub(super) enum ManagedSpawnError {
    /// Refused before the one-shot launch fence could be consumed: no process
    /// was started and none may be. The persisted intent, if any, stays open
    /// for reconciliation.
    Refused(anyhow::Error),
    /// The fence was (or may have been) consumed: whether a process exists is
    /// ambiguous until reconciled. The caller must not launch again.
    Ambiguous(anyhow::Error),
}

impl ManagedSpawn {
    /// The launcher command line with the prompt replaced by its digest, so a
    /// capsule never stores user content. An empty prompt stays empty: the
    /// command builder omits it, and the projection must have the same shape.
    fn command_projection(&self, executor: &AgentExecutor) -> Result<Vec<String>> {
        let prompt = if self.prompt.is_empty() {
            String::new()
        } else {
            prompt_placeholder(&self.prompt)
        };
        executor
            .prepare_launch_command(
                &self.session.id,
                &self.agent_type,
                &self.model,
                &prompt,
                self.working_copy_mode,
                Some(self.workspace.as_path()),
                None,
                Some(self.task_manager_socket.as_path()),
                Some(self.session_socket.as_path()),
                &self.env_vars,
                &self.extra_cli_args,
                self.headless,
            )
            .map_err(|error| anyhow::anyhow!("assemble the launcher command: {error}"))
    }
}

impl TaskExecutor {
    /// Admit the launch through the supervision ledger and start the agent
    /// launcher under the write-ahead start fence. See the module comment.
    pub(super) async fn spawn_managed_agent(
        &self,
        mut spawn: ManagedSpawn,
    ) -> Result<AgentProcessHandle, ManagedSpawnError> {
        let session_id = spawn.session.id.clone();
        let tenant =
            tenant_context_for_launch(&spawn.session).map_err(ManagedSpawnError::Refused)?;
        let obligations =
            ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant);

        // A workspace-allocating launch committed its obligation, with a
        // provisional capsule, before the workspace existed
        // (`commit_workspace_intent`): this launch continues that obligation
        // rather than admitting a second one.
        let existing = obligations.get(&session_id).await.map_err(|error| {
            ManagedSpawnError::Refused(
                anyhow::Error::new(error).context("read the session's existing obligation"),
            )
        })?;
        let capability =
            probe_admission_capability(&spawn).await.map_err(ManagedSpawnError::Refused)?;
        // The native session id this launch fixes (SS-17): chosen here, passed
        // to the agent with the entry's option after the `--` that ends the
        // launcher's own options, and so named by the capsule's arguments,
        // and recorded with the obligation below, before the launch fence is
        // consumed.
        let native_session_id = fixed_native_session_id(&spawn, existing.as_ref(), &capability);
        if let Some(fixed) = &native_session_id {
            spawn.extra_cli_args.push("--".to_string());
            spawn.extra_cli_args.extend(fixed.agent_arguments());
        }

        // The command line the capsule records, and the executable it names.
        let command = spawn.command_projection(&self.agent_executor).map_err(|error| {
            ManagedSpawnError::Refused(error.context("project the launch for its capsule"))
        })?;
        let program = command
            .first()
            .cloned()
            .ok_or_else(|| ManagedSpawnError::Refused(anyhow::anyhow!("empty launcher command")))?;
        let runtime = resolve_managed_runtime_for_executable(
            &session_id,
            RUNTIME_COMPONENT,
            PathBuf::from(&program),
        )
        .map_err(|error| {
            ManagedSpawnError::Refused(error.context("resolve the managed runtime"))
        })?;
        let coordinator = match runtime.store() {
            Some(activations) => ManagedLaunchCoordinator::new(&obligations, activations),
            None => ManagedLaunchCoordinator::for_development(&obligations),
        };

        let native_id = native_session_id.as_ref().map(|fixed| fixed.id.clone());
        let mut intent = self
            .launch_intent(&spawn, &command, &runtime, &capability, native_id.clone())
            .map_err(|error| {
                ManagedSpawnError::Refused(error.context("build the launch capsule"))
            })?;
        let mut provisional_revision = None;
        let admission = match existing.as_ref() {
            Some(existing) if existing.branch_id.is_some() => {
                let branch_id = existing.branch_id.as_deref().unwrap_or_default();
                intent = intent.with_workspace_branch(branch_id, WORKSPACE_BOUND);
                if let Some(capsule) = existing
                    .launch_capsule
                    .as_ref()
                    .filter(|capsule| capsule_is_provisional(capsule))
                {
                    provisional_revision = Some(capsule.revision.clone());
                }
                let start_root = existing.start_effect_root_id.as_deref().ok_or_else(|| {
                    ManagedSpawnError::Refused(anyhow::anyhow!(
                        "the existing obligation has no start-effect root"
                    ))
                })?;
                // The obligation was committed before this id was chosen: it
                // is recorded on it now, write-once, before its capsule is
                // bound and so before its launch fence exists (SS-17).
                if let Some(id) = native_id.as_deref() {
                    obligations.record_native_session_id(&session_id, id).await.map_err(
                        |error| {
                            ManagedSpawnError::Refused(
                                anyhow::Error::new(error)
                                    .context("record the launch's native session id"),
                            )
                        },
                    )?;
                }
                intent.build_for_existing(&existing.obligation_id, start_root)
            }
            _ => intent.build(),
        }
        .map_err(|error| ManagedSpawnError::Refused(error.context("build the launch capsule")))?;

        // The attestation is prepared again from the same inputs, immediately
        // before the spawn, and compared with what was committed.
        let reprojected = spawn
            .command_projection(&self.agent_executor)
            .map_err(ManagedSpawnError::Refused)?;
        let prepared = PreparedLaunchAttestation {
            executable_identity: runtime.executable_identity().to_string(),
            working_directory: spawn.workspace.to_string_lossy().into_owned(),
            arguments: redact_launch_arguments(&reprojected[1..]),
            activation_payloads: runtime.payloads().to_vec(),
        };
        let attested = match provisional_revision {
            Some(revision) => {
                coordinator
                    .admit_local_launch_bound(
                        &revision,
                        admission,
                        runtime.payloads(),
                        &prepared,
                        &local_executor_id(),
                    )
                    .await
            }
            None => {
                coordinator
                    .admit_local_launch(
                        admission,
                        runtime.payloads(),
                        &prepared,
                        &local_executor_id(),
                    )
                    .await
            }
        }
        .map_err(ManagedSpawnError::Refused)?;

        // Where the runner writes its manifest, and so what the obligation
        // records as its `runner_manifest_id` (Agent Session Supervision §4,
        // operator decision 2026-12-06, requirement 1): this daemon's
        // per-session default path, which depends on neither its process nor
        // the per-launch socket directory the runner is given, so a daemon
        // that restarts finds it through the ledger.
        #[cfg(target_os = "linux")]
        let manifest = ah_core::task_manager_wire::runner_manifests_dir().join(
            ah_core::task_manager_wire::runner_manifest_file_name(&session_id),
        );
        #[cfg(not(target_os = "linux"))]
        let manifest = format!("process-launcher:{}", runtime.executable_identity());
        // The daemon's stable task-manager socket, which a supervised runner
        // reconnects to (requirement 2).
        #[cfg(target_os = "linux")]
        let daemon_socket = self.daemon_task_manager_socket.clone();
        let runner_supervision = self.runner_supervision.clone();
        let ManagedSpawn {
            session: _,
            task_id: _,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            workspace,
            task_manager_socket,
            session_socket,
            env_vars,
            env_remove,
            extra_cli_args,
            headless,
            secrets,
            credential_references: _,
        } = spawn;
        // `runner_args` are the runner's supervision flags (the epoch of the
        // consumed launch fence and the `[supervision]` settings, §3.3): the
        // execution's, appended at the spawn and never part of the capsule
        // attested above (`spawn_agent_process_observed_with_runner_args`).
        // Where the runner runs (`specs/Live-Upgrades.md` § Who starts the
        // runner): a unit of its own where the daemon may start one, its child
        // otherwise.
        let placement = self.runner_placement(&session_id).await;
        let start = |observer: Option<ah_core::agent_executor::SpawnObserver>,
                     runner_args: Vec<String>| async {
            self.agent_executor
                .spawn_agent_process_observed_with_runner_args(
                    &session_id,
                    &agent_type,
                    &model,
                    &prompt,
                    working_copy_mode,
                    Some(workspace.as_path()),
                    None,
                    Some(task_manager_socket),
                    Some(session_socket),
                    env_vars,
                    env_remove,
                    extra_cli_args,
                    headless,
                    observer,
                    secrets,
                    runner_args,
                    placement,
                )
                .await
        };

        #[cfg(target_os = "linux")]
        {
            coordinator
                .run_attested_spawn_with_identity(attested, |authorization| async move {
                    let (started, root) = tokio::sync::oneshot::channel();
                    // The epoch and the execution id go to the runner's
                    // manifest, which a daemon that restarts validates the
                    // reconnecting runner against (Agent Session Supervision
                    // §4 step 3); the manifest's path and the daemon's socket
                    // are the decision of 2026-12-06.
                    let runner_args = runner_supervision.runner_args_for_execution(
                        &ah_session_supervision::runner_settings::SupervisedRunner {
                            execution_epoch: authorization.execution_epoch(),
                            execution_id: &authorization.allocation().execution_id,
                            runner_manifest: &manifest,
                            daemon_socket: daemon_socket.as_deref(),
                        },
                    );
                    let handle = start(
                        Some(Box::new(move |root| {
                            let _ = started.send(root);
                        })),
                        runner_args,
                    )
                    .await?;
                    // The owner reports the root as soon as the kernel accepted
                    // the spawn. A closed channel means it never did.
                    let root = match root.await {
                        Ok(root) => root,
                        Err(_) => {
                            let reason = match handle.await {
                                Ok(outcome) => outcome
                                    .error
                                    .unwrap_or_else(|| "launcher exited before it started".into()),
                                Err(error) => format!("launcher owner failed: {error}"),
                            };
                            anyhow::bail!("the agent launcher was not started: {reason}");
                        }
                    };
                    let identity = ah_session_supervision::local_process_identity(
                        authorization.allocation(),
                        root.pid,
                        &manifest.to_string_lossy(),
                    )?;
                    Ok((handle, identity))
                })
                .await
                .map_err(ManagedSpawnError::Ambiguous)
        }
        // Identity publication on macOS and Windows needs their containment
        // identities (milestones M4m and M4w); until then the fence is
        // consumed and the obligation stays `launching`, which is reconcilable.
        #[cfg(not(target_os = "linux"))]
        {
            let _ = manifest;
            // No identity is published here (M4m, M4w), and the runner has no
            // session cgroup to report: it is given no epoch.
            let runner_args = runner_supervision.runner_args(None);
            coordinator
                .run_attested_spawn(
                    attested,
                    |_effect| async move { start(None, runner_args).await },
                )
                .await
                .map_err(ManagedSpawnError::Ambiguous)
        }
    }

    /// The secret-free launch intent of a REST first launch.
    fn launch_intent(
        &self,
        spawn: &ManagedSpawn,
        command: &[String],
        runtime: &ah_session_supervision::ResolvedManagedRuntime,
        capability: &AdmissionCapability,
        native_session_id: Option<String>,
    ) -> Result<CanonicalLaunchIntent> {
        launch_intent_for(
            LaunchIntentInputs {
                session: &spawn.session,
                task_id: spawn.task_id.clone(),
                working_directory: spawn.workspace.as_path(),
                arguments: redact_launch_arguments(&command[1..]),
                model: &spawn.model,
                working_copy_mode: spawn.working_copy_mode,
                headless: spawn.headless,
                environment_names: spawn.env_vars.iter().map(|(name, _)| name.as_str()).collect(),
                credential_references: spawn.credential_references.clone(),
                capability,
                native_session_id,
            },
            runtime,
        )
    }

    /// Where the runner of `session_id` runs (`specs/Live-Upgrades.md` § Who
    /// starts the runner; Agent Session Supervision §3.2 rule 3).
    ///
    /// On Linux, for an executor that starts its runners as units
    /// (`TaskExecutor::with_runner_units`, the per-user daemon) and with a
    /// systemd user manager answering, it is a transient user service of its
    /// own: generation 1, `ah-runner-<session id>-1`, since a launch through
    /// here adopts no predecessor (a hand-over's runner is started by the
    /// runner it replaces). Otherwise it is this process's child, as the
    /// fallback of rule 3 there, and the log says why: no user manager, or a
    /// session id that cannot be part of a unit's name.
    pub(super) async fn runner_placement(
        &self,
        session_id: &str,
    ) -> ah_core::agent_executor::RunnerPlacement {
        use ah_core::agent_executor::{RunnerPlacement, UserUnitRunner};
        if !self.runner_units || !cfg!(target_os = "linux") {
            return RunnerPlacement::Child;
        }
        #[cfg(unix)]
        let reachable =
            tokio::task::spawn_blocking(ah_proc_contain::runner_env::user_manager_reachable)
                .await
                .unwrap_or(false);
        #[cfg(not(unix))]
        let reachable = false;
        if !reachable {
            info!(
                session_id,
                "no systemd user manager answers: the runner is started as this daemon's child, \
                 in its unit, and does not outlive a stop of that unit (Live-Upgrades.md § Who \
                 starts the runner, rule 3)"
            );
            return RunnerPlacement::Child;
        }
        let run_dir = ah_core::task_manager_wire::runner_manifests_dir();
        // A unit runs in the user manager's mount namespace, not this
        // daemon's: where the daemon is hosted in a sandboxed service (a
        // private /tmp, a hidden /home), the unit would not find the run
        // directory its output goes to, or the `ah` it executes, and would
        // fail before it runs (`status=209/STDOUT`). The runner is then this
        // daemon's child, which sees what the daemon sees.
        #[cfg(unix)]
        {
            let probe_dir = run_dir.parent().unwrap_or(&run_dir).to_path_buf();
            let refusal = match std::env::current_exe() {
                Ok(program) => {
                    runner_unit_refusal(
                        move || {
                            ah_proc_contain::runner_env::user_manager_sees(&probe_dir, &program)
                        },
                        RUNNER_UNIT_PROBE_BOUND,
                    )
                    .await
                }
                Err(error) => Some(format!("this executable's path is unknown: {error}")),
            };
            if let Some(why) = refusal {
                info!(
                    session_id,
                    why = %why,
                    "the systemd user manager does not see this daemon's files: the runner is \
                     started as this daemon's child, in its unit, and does not outlive a stop \
                     of that unit (Live-Upgrades.md § Who starts the runner, rule 3)"
                );
                return RunnerPlacement::Child;
            }
        }
        match UserUnitRunner::first_runner(session_id, &run_dir) {
            Some(runner) => {
                info!(
                    session_id,
                    unit = %runner.unit,
                    "the runner is started as a transient user service of its own"
                );
                RunnerPlacement::UserUnit(runner)
            }
            None => {
                warn!(
                    session_id,
                    "the session id cannot be part of a unit name: the runner is started as \
                     this daemon's child, in its unit, and does not outlive a stop of that unit"
                );
                RunnerPlacement::Child
            }
        }
    }

    /// Commit the obligation of a launch that is about to allocate its own
    /// workspace, before that allocation (SS-1 and section 3.1, rule 7).
    ///
    /// The obligation names `branch_id`, the ownership root the workspace is
    /// created as (and so the owner identity), and carries a provisional
    /// capsule: everything known without the workspace, with the working
    /// directory of the *source* the workspace is derived from. A crash after
    /// this commit leaves a `planned` obligation that a reconciler can match to
    /// whatever `ah branch create` made under `branch_id`; a crash before it
    /// leaves nothing allocated. The launcher resolved here is the one the
    /// launch will run, and the final capsule must name the same runtime.
    pub(super) async fn commit_workspace_intent(
        &self,
        session: &Session,
        source: &Path,
        branch_id: &str,
        launcher: &Path,
    ) -> Result<()> {
        let tenant = tenant_context_for_launch(session)?;
        let obligations =
            ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant);
        let runtime = resolve_managed_runtime_for_executable(
            &session.id,
            RUNTIME_COMPONENT,
            launcher.to_path_buf(),
        )
        .context("resolve the managed runtime for the workspace intent")?;
        let task_id = self.session_task_id(session).await.ok().flatten();
        // The same reference the final capsule records (`ManagedSpawn`), so
        // a reconciler reading the provisional one finds the key's entry too.
        let credential_references = self
            .session_store
            .session_llm_credential_reference(&session.id)
            .await
            .into_iter()
            .collect();
        // The capability is probed against the binary the launcher will run, in
        // the environment it will be handed, and neither exists before the
        // workspace does: the provisional capsule records that nothing was
        // probed (a refusal, so recovery never relaunches from it), and the
        // final capsule replaces it with the real probe.
        let capability = admission_capability(
            session.agent.agent.software,
            launch_backend(session),
            Err(&ah_recovery_capability::Refusal::ProbeFailed {
                reason: "the capability is probed when the launch's workspace exists".to_string(),
            }),
            &session.agent.agent.version,
        )
        .map_err(|refusal| anyhow::anyhow!("no recovery capability classification: {refusal}"))?;
        let intent = launch_intent_for(
            LaunchIntentInputs {
                session,
                task_id,
                working_directory: source,
                arguments: Vec::new(),
                model: session.agent.model.as_str(),
                working_copy_mode: parse_working_copy_mode(&session.workspace.snapshot_provider),
                headless: true,
                environment_names: Vec::new(),
                credential_references,
                capability: &capability,
                // Chosen with the final capsule, once the agent is probed.
                native_session_id: None,
            },
            &runtime,
        )?
        .with_workspace_branch(branch_id, WORKSPACE_PROVISIONAL);
        let provisional = intent.build().context("build the workspace intent")?;
        let coordinator = match runtime.store() {
            Some(activations) => ManagedLaunchCoordinator::new(&obligations, activations),
            None => ManagedLaunchCoordinator::for_development(&obligations),
        };
        coordinator
            .admit_workspace_intent(&provisional)
            .await
            .context("commit the workspace intent before provisioning")?;
        Ok(())
    }
}

/// What the capsule of a launch is built from, whether it is the provisional
/// one committed before the workspace exists or the final one.
struct LaunchIntentInputs<'a> {
    session: &'a Session,
    task_id: Option<String>,
    working_directory: &'a Path,
    /// Already redacted command arguments (empty for a provisional capsule).
    arguments: Vec<String>,
    model: &'a str,
    working_copy_mode: WorkingCopyMode,
    headless: bool,
    /// Names of the environment variables the launcher receives.
    environment_names: Vec<&'a str>,
    /// References to the secrets behind some of those variables
    /// ([`ManagedSpawn::credential_references`]).
    credential_references: Vec<String>,
    /// What the probe of the agent binary decided (or, provisionally, that
    /// none ran).
    capability: &'a AdmissionCapability,
    /// The native session id the launch fixes and passes (SS-17), recorded
    /// with the obligation; `None` when it fixes none.
    native_session_id: Option<String>,
}

fn launch_intent_for(
    inputs: LaunchIntentInputs<'_>,
    runtime: &ah_session_supervision::ResolvedManagedRuntime,
) -> Result<CanonicalLaunchIntent> {
    let session = inputs.session;
    let software = session.agent.agent.software;
    let backend = launch_backend(session);
    let capability = inputs.capability;
    let env_keys = environment_key_allowlist(inputs.environment_names.iter().copied());
    let mut settings = BTreeMap::new();
    settings.insert(
        "workingCopyMode".to_string(),
        format!("{:?}", inputs.working_copy_mode),
    );
    settings.insert("headless".to_string(), inputs.headless.to_string());
    settings.extend(capability.policy_settings());
    let workspace_provider = match session.workspace.snapshot_provider.trim() {
        "" => "in-place".to_string(),
        provider => provider.to_string(),
    };
    Ok(CanonicalLaunchIntent {
        session_id: session.id.clone(),
        task_id: inputs.task_id,
        branch_id: None,
        owner_id: None,
        launch_surface_id: "rest-task".to_string(),
        agent_software: software,
        integration_kind: integration_kind(backend).to_string(),
        agent_version_constraint: capability.agent_version_constraint.clone(),
        capability_revision: capability.capability_revision.clone(),
        executable_identity: runtime.executable_identity().to_string(),
        working_directory: inputs.working_directory.to_string_lossy().into_owned(),
        arguments: inputs.arguments,
        policy_settings: settings,
        environment_key_allowlist: env_keys.clone(),
        // A one-off provider key is recorded as its variable name (in
        // `environment_key_allowlist`, from the launch's environment) and the
        // `vault://` reference to the entry the session holds it in, never
        // the value (section 3.1 rule 3). With no entry (no vault on this
        // device) there is no reference, and recovery reports the missing
        // credential.
        credential_references: inputs.credential_references,
        policies: CanonicalLaunchPolicyInputs {
            sandbox: serde_json::to_value(&session.sandbox)?,
            approval: serde_json::Value::Null,
            tools: serde_json::to_value(&session.allowed_tools)?,
            network: serde_json::Value::Null,
            filesystem: serde_json::json!({ "workspaceProvider": workspace_provider }),
            secrets: serde_json::json!({
                "referencesOnly": true,
                "environmentKeys": env_keys,
            }),
            resources: serde_json::json!({ "executor": local_executor_id() }),
        },
        // A launch that names no model (an ACP stand-in rejects any
        // explicit one) records the agent's own default, never an empty
        // explicit model the ledger would refuse.
        model: match inputs.model.trim() {
            "" => ah_local_db::LaunchModelSelection::AgentDefault,
            model => model.to_string().into(),
        },
        provider_account_reference: None,
        import_mode: AhrImportMode::Native,
        context_policy: "fresh-start".to_string(),
        workspace_provider,
        runtime_payload: runtime.classification().clone(),
        activation_payloads: runtime.payloads().to_vec(),
        native_identities: ah_local_db::NativeSessionIdentities {
            native_session_id: inputs.native_session_id,
            ..Default::default()
        },
    })
}

/// The native session id a launch fixes (Agent Session Supervision SS-17):
/// for a native CLI whose selected capability entry declares a fixed-id
/// launch option, a fresh UUID, or the one the session's obligation already
/// records (a recorded id is never replaced, so a launch that continues an
/// obligation keeps it). `None`, and nothing is recorded, when
///
/// - the selected entry declares no such option, or nothing was selected
///   (`AdmissionCapability::choose_native_session_id`);
/// - the agent has no direct launcher (`ah <agent>`), the only launcher that
///   hands the agent the arguments after its `--`; or
/// - the launch already hands the agent native arguments after a `--` (a
///   session branch child resuming its seeded session, the Manager's
///   proxy-fed baseline and forks naming their own conversation): those
///   arguments choose the native session the agent runs, and SS-17 does not
///   say which of the two ids such a launch would run under.
fn fixed_native_session_id(
    spawn: &ManagedSpawn,
    existing: Option<&ah_local_db::SessionObligation>,
    capability: &AdmissionCapability,
) -> Option<ah_session_supervision::FixedNativeSessionId> {
    let mut fixed = capability.choose_native_session_id()?;
    let software = spawn.session.agent.agent.software;
    if launch_backend(&spawn.session) != Backend::NativeCli || !software.has_direct_launcher() {
        return None;
    }
    if spawn.extra_cli_args.iter().any(|argument| argument == "--") {
        info!(
            session_id = %spawn.session.id,
            "the launch passes its own native arguments; no native session id is fixed for it"
        );
        return None;
    }
    if let Some(recorded) =
        existing.and_then(|obligation| obligation.native_identities.native_session_id.clone())
    {
        fixed.id = recorded;
    }
    Some(fixed)
}

/// The backend a REST launch runs its agent through: the ACP client when the
/// session names an ACP adapter, the agent's native CLI otherwise.
fn launch_backend(session: &Session) -> Backend {
    if session.agent.acp_stdio_launch_command.is_some() {
        Backend::AcpAdapter
    } else {
        Backend::NativeCli
    }
}

/// Probe the agent binary or ACP adapter the launch will run, in the
/// environment the launcher hands it, and decide what the obligation records
/// (section 6, SS-7). Nothing is run for an entry that can never be selected
/// (no probe or no tested range: `probe_plan`).
///
/// A refused selection is recorded (`capabilitySelection = refused:<why>`,
/// the requested version, the classified revision) and the launch proceeds,
/// as a launch of an entry that is not `Supported` already does: supervision
/// is not promised, and recovery refuses to relaunch a record whose
/// selection was refused. Whether a refused selection should instead refuse
/// the first launch is an open decision of SS-7 (it would refuse every
/// launch of an agent whose installed version is outside its tested range).
/// A software/backend pair the registry does not classify is refused.
async fn probe_admission_capability(spawn: &ManagedSpawn) -> Result<AdmissionCapability> {
    let session = &spawn.session;
    let software = session.agent.agent.software;
    let backend = launch_backend(session);
    // The probe runs the agent binary (or the ACP adapter, which starts the
    // agent) from this server, so it removes what the launch removes,
    // including the server's own secrets the spawn scrubs.
    let environment = ah_agents::recovery_probe::LaunchEnvironment {
        set: spawn.env_vars.clone(),
        removed: ah_core::agent_executor::with_server_only_env_vars(spawn.env_remove.clone()),
    };
    let outcome = match ah_recovery_capability::registry().probe_plan(software, backend) {
        Ok(spec) => Ok(ah_agents::recovery_probe::probe(
            software,
            backend,
            spec,
            &environment,
            session.agent.acp_stdio_launch_command.as_ref(),
        )
        .await),
        Err(refusal) => Err(refusal),
    };
    let decided = admission_capability(
        software,
        backend,
        outcome.as_ref(),
        &session.agent.agent.version,
    )
    .map_err(|refusal| anyhow::anyhow!("no recovery capability classification: {refusal}"))?;
    // The recorded agent executable is the file and its version
    // (`specs/Live-Upgrades.md` § Which Binaries a Restart Uses, "Recorded
    // agent executable"): the canonical path of what the launch resolves,
    // recorded only when its bytes are the ones the probe digested, so a
    // relaunch can point the agent's resolution at it
    // (`ah_session_supervision::continuation_launch`).
    let probed_native = backend == Backend::NativeCli && decided.agent_executable_digest.is_some();
    let decided = match probed_native
        .then(|| ah_agents::recovery_probe::launch_executable(software, &environment))
        .flatten()
        .and_then(|path| std::fs::canonicalize(path).ok())
    {
        Some(path) => match ah_agents::recovery_probe::executable_digest(&path).await {
            Ok(digest) => decided.with_agent_executable_path(&path.to_string_lossy(), &digest),
            Err(_) => decided,
        },
        None => decided,
    };
    if let Some(refusal) = &decided.refusal {
        warn!(
            session_id = %session.id,
            "the recovery capability of this launch was not selected ({refusal}); \
             supervision is not promised and recovery will refuse to relaunch it"
        );
    }
    Ok(decided)
}

/// The bound on the whole user-manager probe of `runner_placement`, above the
/// probe's own ([`ah_proc_contain::runner_env::USER_MANAGER_PROBE_TIMEOUT`],
/// which stops its unit): a launch never waits longer than this to learn
/// where its runner goes.
#[cfg(unix)]
const RUNNER_UNIT_PROBE_BOUND: std::time::Duration =
    ah_proc_contain::runner_env::USER_MANAGER_PROBE_TIMEOUT
        .saturating_add(std::time::Duration::from_secs(2));

/// Run `probe` (a blocking check that the user manager sees this daemon's
/// files) for at most `bound`; `None` when it passed, otherwise why the
/// runner must stay this daemon's child: the probe's refusal, a probe that
/// panicked, or one that did not answer in time.
#[cfg(unix)]
async fn runner_unit_refusal<F>(probe: F, bound: std::time::Duration) -> Option<String>
where
    F: FnOnce() -> Result<(), String> + Send + 'static,
{
    match tokio::time::timeout(bound, tokio::task::spawn_blocking(probe)).await {
        Ok(Ok(Ok(()))) => None,
        Ok(Ok(Err(why))) => Some(why),
        Ok(Err(error)) => Some(format!("the probe did not complete: {error}")),
        Err(_) => Some(format!(
            "the probe did not answer within {} s",
            bound.as_secs_f64()
        )),
    }
}

#[cfg(all(test, unix))]
mod runner_unit_probe_tests {
    use super::runner_unit_refusal;
    use std::time::{Duration, Instant};

    /// A probe that passes lets the runner be a unit.
    #[tokio::test]
    async fn a_passing_probe_allows_a_unit() {
        assert_eq!(
            runner_unit_refusal(|| Ok(()), Duration::from_secs(5)).await,
            None
        );
    }

    /// A probe that refuses keeps the runner the daemon's child, with the
    /// probe's reason.
    #[tokio::test]
    async fn a_failed_probe_keeps_the_runner_a_child() {
        let why = runner_unit_refusal(
            || Err("did not find /tmp/x".to_string()),
            Duration::from_secs(5),
        )
        .await
        .expect("a refusal");
        assert_eq!(why, "did not find /tmp/x");
    }

    /// A probe that does not answer keeps the runner the daemon's child once
    /// the bound passes, not when the probe ends.
    #[tokio::test]
    async fn a_probe_that_does_not_answer_keeps_the_runner_a_child_in_time() {
        let started = Instant::now();
        let why = runner_unit_refusal(
            || {
                std::thread::sleep(Duration::from_secs(3));
                Ok(())
            },
            Duration::from_millis(200),
        )
        .await
        .expect("a refusal");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(why.contains("did not answer"), "{why}");
    }

    /// A probe that panics keeps the runner the daemon's child.
    #[tokio::test]
    async fn a_panicking_probe_keeps_the_runner_a_child() {
        let why = runner_unit_refusal(|| panic!("probe"), Duration::from_secs(5))
            .await
            .expect("a refusal");
        assert!(why.contains("did not complete"), "{why}");
    }
}
