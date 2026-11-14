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
//!    SS-7), then projects the launch to a secret-free capsule (argv with
//!    sensitive options dropped and the prompt replaced by its digest,
//!    environment *names* only),
//! 2. commits the obligation and capsule, and pins the runtime payload the
//!    capsule names,
//! 3. commits the allocation fence and the `allocated` phase,
//! 4. attests an independently re-prepared command against the committed
//!    capsule, and
//! 5. consumes the one-shot launch fence in the same step that spawns,
//!
//! and after the spawn it publishes the started process's stable identity,
//! moving the obligation to `live`. A failure at or after step 5 leaves the
//! consumed, outstanding fence for reconciliation; this module never retries a
//! spawn and never fabricates an identity. A resumed relaunch is a recovery
//! attempt under a recovery claim (specs section 4) and does not pass through
//! here: it is owned by milestone M5.

use std::collections::BTreeMap;

use ah_domain_types::AhrImportMode;
use ah_recovery_capability::Backend;
use ah_session_supervision::{
    AdmissionCapability, CanonicalLaunchIntent, CanonicalLaunchPolicyInputs,
    ManagedLaunchCoordinator, PreparedLaunchAttestation, admission_capability,
    environment_key_allowlist, integration_kind, local_executor_id, prompt_placeholder,
    redact_launch_arguments, resolve_managed_runtime_for_executable,
};

use super::*;

/// The component name the runtime payload of a REST-launched session is
/// pinned under.
const RUNTIME_COMPONENT: &str = "ah-runtime";

/// Everything the REST executor hands the launcher process, kept together so
/// the capsule projection and the spawn are computed from the same values.
pub(super) struct ManagedSpawn<'a> {
    pub session: &'a Session,
    pub task_id: Option<String>,
    pub agent_type: &'a str,
    pub model: &'a str,
    pub prompt: &'a str,
    pub working_copy_mode: WorkingCopyMode,
    pub workspace: PathBuf,
    pub task_manager_socket: PathBuf,
    pub session_socket: PathBuf,
    pub env_vars: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub extra_cli_args: Vec<String>,
    pub headless: bool,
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

impl ManagedSpawn<'_> {
    /// The launcher command line with the prompt replaced by its digest, so a
    /// capsule never stores user content. An empty prompt stays empty: the
    /// command builder omits it, and the projection must have the same shape.
    fn command_projection(&self, executor: &AgentExecutor) -> Result<Vec<String>> {
        let prompt = if self.prompt.is_empty() {
            String::new()
        } else {
            prompt_placeholder(self.prompt)
        };
        executor
            .prepare_launch_command(
                &self.session.id,
                self.agent_type,
                self.model,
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
        spawn: ManagedSpawn<'_>,
    ) -> Result<AgentProcessHandle, ManagedSpawnError> {
        let session_id = spawn.session.id.clone();
        let tenant =
            tenant_context_for_launch(spawn.session).map_err(ManagedSpawnError::Refused)?;
        let obligations =
            ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant);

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

        let capability =
            probe_admission_capability(&spawn).await.map_err(ManagedSpawnError::Refused)?;
        let admission = self
            .launch_intent(&spawn, &command, &runtime, &capability)
            .and_then(CanonicalLaunchIntent::build)
            .map_err(|error| {
                ManagedSpawnError::Refused(error.context("build the launch capsule"))
            })?;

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
        let attested = coordinator
            .admit_local_launch(
                admission,
                runtime.payloads(),
                &prepared,
                &local_executor_id(),
            )
            .await
            .map_err(ManagedSpawnError::Refused)?;

        let manifest = format!("process-launcher:{}", runtime.executable_identity());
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
        } = spawn;
        let start = |observer: Option<ah_core::agent_executor::SpawnObserver>| async {
            self.agent_executor
                .spawn_agent_process_observed(
                    &session_id,
                    agent_type,
                    model,
                    prompt,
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
                )
                .await
        };

        #[cfg(target_os = "linux")]
        {
            coordinator
                .run_attested_spawn_with_identity(attested, |authorization| async move {
                    let (started, root) = tokio::sync::oneshot::channel();
                    let handle = start(Some(Box::new(move |root| {
                        let _ = started.send(root);
                    })))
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
                        &manifest,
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
            coordinator
                .run_attested_spawn(attested, |_effect| async move { start(None).await })
                .await
                .map_err(ManagedSpawnError::Ambiguous)
        }
    }

    /// The secret-free launch intent of a REST first launch.
    fn launch_intent(
        &self,
        spawn: &ManagedSpawn<'_>,
        command: &[String],
        runtime: &ah_session_supervision::ResolvedManagedRuntime,
        capability: &AdmissionCapability,
    ) -> Result<CanonicalLaunchIntent> {
        let session = spawn.session;
        let software = session.agent.agent.software;
        let backend = launch_backend(session);
        let env_keys =
            environment_key_allowlist(spawn.env_vars.iter().map(|(name, _)| name.as_str()));
        let mut settings = BTreeMap::new();
        settings.insert(
            "workingCopyMode".to_string(),
            format!("{:?}", spawn.working_copy_mode),
        );
        settings.insert("headless".to_string(), spawn.headless.to_string());
        settings.extend(capability.policy_settings());
        let workspace_provider = match session.workspace.snapshot_provider.trim() {
            "" => "in-place".to_string(),
            provider => provider.to_string(),
        };
        Ok(CanonicalLaunchIntent {
            session_id: session.id.clone(),
            task_id: spawn.task_id.clone(),
            branch_id: None,
            owner_id: None,
            launch_surface_id: "rest-task".to_string(),
            agent_software: software,
            integration_kind: integration_kind(backend).to_string(),
            agent_version_constraint: capability.agent_version_constraint.clone(),
            capability_revision: capability.capability_revision.clone(),
            executable_identity: runtime.executable_identity().to_string(),
            working_directory: spawn.workspace.to_string_lossy().into_owned(),
            arguments: redact_launch_arguments(&command[1..]),
            policy_settings: settings,
            environment_key_allowlist: env_keys.clone(),
            // A one-off provider key has no registered credential to refer to;
            // its retention policy is an open M1 requirement, so none is
            // recorded and recovery of such a session reports a missing
            // credential rather than holding a copy.
            credential_references: Vec::new(),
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
            model: match spawn.model.trim() {
                "" => ah_local_db::LaunchModelSelection::AgentDefault,
                model => model.to_string().into(),
            },
            provider_account_reference: None,
            import_mode: AhrImportMode::Native,
            context_policy: "fresh-start".to_string(),
            workspace_provider,
            runtime_payload: runtime.classification().clone(),
            activation_payloads: runtime.payloads().to_vec(),
            native_identities: ah_local_db::NativeSessionIdentities::default(),
        })
    }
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
async fn probe_admission_capability(spawn: &ManagedSpawn<'_>) -> Result<AdmissionCapability> {
    let session = spawn.session;
    let software = session.agent.agent.software;
    let backend = launch_backend(session);
    let environment = ah_agents::recovery_probe::LaunchEnvironment {
        set: spawn.env_vars.clone(),
        removed: spawn.env_remove.clone(),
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
    if let Some(refusal) = &decided.refusal {
        warn!(
            session_id = %session.id,
            "the recovery capability of this launch was not selected ({refusal}); \
             supervision is not promised and recovery will refuse to relaunch it"
        );
    }
    Ok(decided)
}
