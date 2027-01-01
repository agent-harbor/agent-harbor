// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI launch path's half of session prompt assembly
//! (`specs/Enabled-Practices.md` § "Prompt assembly", milestone EP2).
//!
//! `ah agent start --role`, every `ah <agent>` launcher and `ah session new`
//! reach [`AgentStartArgs::resolve_prompt_snapshot`]. It answers the session's
//! [`PromptSnapshot`] in one of two ways:
//!
//! * the REST server's task executor assembled it already and passed it with
//!   the hidden `--prompt-snapshot <PATH>` flag (server sessions, SDK and
//!   workflow sub-sessions, reviewers, resumed and forked sessions) — it is
//!   delivered verbatim, never re-assembled from this host's configuration;
//! * otherwise it is assembled here from the launch's configuration through
//!   the shared [`ah_prompt_assembly::assemble`]: for a launch with `--role`,
//!   from that role's resolved Extension set; for a launch without one, from
//!   the task's set, as the base prompt and the fragments that name no role
//!   (`specs/Agent-Notification-Channel.md` ANC-AREQ4: every session Agent
//!   Harbor launches receives the `ah-lib` base prompt).
//!
//! The assembly itself lives in the `ah-prompt-assembly` library so the server
//! and the CLI cannot assemble differently.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::{Arc, OnceLock};

use ah_prompt_assembly::extensions::{load_extensions, role_extension_set};
use ah_prompt_assembly::origins::{key_origin, refuse_extension_base_prompt};
use ah_prompt_assembly::{AssemblyRequest, PromptSnapshot, assemble};
use ah_workflows::prompt_program::PromptProgramRuntime;
use anyhow::Context as _;

use super::start::AgentStartArgs;

/// The private variable that hands a snapshot this launch already assembled to
/// the re-run of the same launch (the delegated cgroup scope relaunch, the
/// branch-view re-run), naming a private file that holds it. The re-run
/// consumes it — removes it from its environment — the first time it resolves
/// its prompt, so the agent it starts never inherits it.
pub(crate) const PROMPT_SNAPSHOT_HANDOFF_ENV: &str = "AH_PRIVATE_PROMPT_SNAPSHOT_HANDOFF";

/// The session's prompt, resolved once per launch and shared by every reader:
/// the refusal check in argument validation, delivery in `build_agent_config`,
/// an empty start's first follow-up, and the local snapshot record. Prompt
/// programs are code; running them once per reader could give the readers
/// different text, so the recorded snapshot could differ from the text the
/// agent received.
///
/// A clone of the arguments taken after resolution shares the result. The
/// handoff file, once written, lives as long as the last clone, which outlives
/// the re-run that reads it.
///
/// The resolution is kept together with the inputs that select it — the
/// agent (its channel decides the delivery and the tier), the role and a
/// `--prompt-snapshot` path. A caller that changes one of them afterwards gets
/// a fresh resolution rather than a stale one; a launch never does.
#[derive(Clone, Default)]
pub struct ResolvedPrompt {
    snapshot: OnceLock<(PromptInputs, Option<PromptSnapshot>)>,
    handoff: OnceLock<Arc<tempfile::NamedTempFile>>,
}

/// What selects a launch's prompt besides its configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PromptInputs {
    agent: ah_domain_types::AgentSoftware,
    role: Option<String>,
    prompt_snapshot: Option<std::path::PathBuf>,
}

impl AgentStartArgs {
    /// The session's assembled prompt: the server-assembled snapshot, the
    /// `--role` prompt, or for a launch without a role the base prompt
    /// (ANC-AREQ4). `Some` for every launch this resolves for; the `Option`
    /// stays for the callers that read it on paths without a local assembly.
    ///
    /// Resolved once per launch ([`ResolvedPrompt`]) and answered from that
    /// one resolution afterwards, in this process and — through
    /// [`Self::prompt_snapshot_handoff`] — in a re-run of it.
    ///
    /// # Errors
    ///
    /// An unreadable or invalid `--prompt-snapshot` file, an unknown role, and
    /// every assembly failure (a missing or empty base prompt, a missing
    /// fragment, a failing prompt program, an unresolved option). A failure
    /// is not cached: the launch is refused on it.
    pub(crate) fn resolve_prompt_snapshot(&self) -> anyhow::Result<Option<PromptSnapshot>> {
        let inputs = self.prompt_inputs();
        if let Some((resolved_for, resolved)) = self.resolved_prompt.snapshot.get() {
            if *resolved_for == inputs {
                return Ok(resolved.clone());
            }
            // The inputs changed after the launch resolved its prompt: answer
            // for the current ones without replacing the launch's resolution.
            return self.resolve_prompt_snapshot_uncached();
        }
        let resolved = self.resolve_prompt_snapshot_uncached()?;
        Ok(self.resolved_prompt.snapshot.get_or_init(|| (inputs, resolved)).1.clone())
    }

    /// Whether this launch runs one of Agent Harbor's provider-session
    /// adapters ([`crate::acp::is_provider_session_adapter`]).
    pub(crate) fn provider_session_adapter(&self) -> bool {
        self.agent == ah_domain_types::AgentSoftware::Acp
            && self
                .acp_agent_cmd
                .as_deref()
                .is_some_and(crate::acp::is_provider_session_adapter)
    }

    fn prompt_inputs(&self) -> PromptInputs {
        PromptInputs {
            agent: self.agent,
            role: self.role.as_deref().map(str::trim).map(str::to_string),
            prompt_snapshot: self.prompt_snapshot.clone(),
        }
    }

    fn resolve_prompt_snapshot_uncached(&self) -> anyhow::Result<Option<PromptSnapshot>> {
        if let Some(path) = &self.prompt_snapshot {
            return read_snapshot(path).map(Some);
        }
        let role = self.role.as_deref().map(str::trim);
        // A provider-session adapter's agent runs in the provider's cloud,
        // with no Agent Harbor tools, workspace or gates, so the base prompt
        // would mislead it (cloud-mgr's decision of 2026-12-10,
        // Claude-Code-Web.md § "Prompts and the sandbox"). An explicit
        // `--role` is still assembled.
        if role.is_none() && self.provider_session_adapter() {
            return Ok(None);
        }
        if let Some(snapshot) = take_handoff(role.unwrap_or_default())? {
            return Ok(Some(snapshot));
        }
        self.assemble_role_prompt(role).map(Some)
    }

    /// The environment entry that hands this launch's already-assembled
    /// snapshot to a re-run of the same launch, or `None` when there is
    /// nothing to hand over (a server-assembled snapshot, which the re-run
    /// receives on its own `--prompt-snapshot` argument).
    ///
    /// # Errors
    ///
    /// When the private handoff file cannot be written.
    pub(crate) fn prompt_snapshot_handoff(&self) -> anyhow::Result<Option<(OsString, OsString)>> {
        if self.prompt_snapshot.is_some() {
            return Ok(None);
        }
        let Some((_, Some(snapshot))) = self.resolved_prompt.snapshot.get() else {
            return Ok(None);
        };
        let file = match self.resolved_prompt.handoff.get() {
            Some(file) => file,
            None => {
                // `NamedTempFile` creates the file readable by its owner only.
                let mut file = tempfile::Builder::new()
                    .prefix("ah-prompt-snapshot-")
                    .suffix(".json")
                    .tempfile()
                    .context("creating the prompt snapshot handoff file")?;
                std::io::Write::write_all(&mut file, snapshot.to_json()?.as_bytes())
                    .context("writing the prompt snapshot handoff file")?;
                self.resolved_prompt.handoff.get_or_init(|| Arc::new(file))
            }
        };
        Ok(Some((
            OsString::from(PROMPT_SNAPSHOT_HANDOFF_ENV),
            file.path().as_os_str().to_os_string(),
        )))
    }

    /// Assemble `role`'s prompt from this launch's configuration, or for a
    /// launch without a role (`None`) its base prompt.
    fn assemble_role_prompt(&self, role: Option<&str>) -> anyhow::Result<PromptSnapshot> {
        // The repository the policy-floor gate and every other session
        // resolution read (`session_repo_root`), not `--cwd` literally: a launch
        // from a subdirectory must assemble the prompt from the repository's
        // `.agents/config.toml` (`specs/Configuration.md` §"Repository discovery").
        let config = crate::config::load_config(self.session_repo_root().as_deref(), None, None)
            .context("loading the configuration the session's prompt is assembled from")?;
        refuse_extension_base_prompt(&config.provenance)?;

        // The task's session set, through the launch's own enablement
        // resolution (floors, `--with`/`--without`, disabled and entitlement
        // clamps, the final step) — the same set the launch materializes.
        let task_set: Vec<String> = match self.resolve_effective_extras()? {
            Some((_, resolution, resolved, _)) => {
                self.refuse_third_party_prompt_programs(&resolution, &resolved)?;
                resolved.iter().map(|item| item.extra.name().to_string()).collect()
            }
            None => Vec::new(),
        };

        let store = crate::extensions_resolve::resolution_store_over(
            &config,
            self.extensions_store_roots(),
        );
        // A launch without a role assembles from the task's own set: there is
        // no role whose `[roles.<role>]` or `--role-with` could change it.
        let effective = match role {
            Some(role) => {
                let (role_additions, role_removals) = self.role_selections(role)?;
                let role_set = role_extension_set(
                    role,
                    &task_set,
                    &config.resolved_json,
                    &role_additions,
                    &role_removals,
                    &store,
                );
                for ineligible in &role_set.ineligible {
                    tracing::warn!(
                        target: "ah::agent::prompt",
                        role = %role,
                        extension = %ineligible.extra,
                        "Per-role Extension not eligible: {}",
                        ineligible.reason
                    );
                }
                // Before any prompt program of theirs runs.
                self.refuse_third_party_role_additions(
                    &config.provenance,
                    &role_set.effective,
                    &task_set,
                )?;
                role_set.effective
            }
            None => task_set.clone(),
        };

        let describe_scope = crate::extensions_resolve::scope_describer(&config);
        let per_task = per_task_options(&self.with_extras);
        let origin = |name: &str| {
            ah_extensions::enablement::describe_enablement_origin(
                name,
                &config.provenance,
                &self.with_extras,
                &self.without_extras,
                &describe_scope,
            )
        };
        let extensions = load_extensions(
            &effective,
            &store,
            &config.resolved_json,
            &per_task,
            &origin,
            &BTreeMap::new(),
        )?;
        let task_extensions = load_extensions(
            &task_set,
            &store,
            &config.resolved_json,
            &per_task,
            &origin,
            &BTreeMap::new(),
        )?;
        let task_versions = task_extensions
            .iter()
            .map(ah_prompt_assembly::AssemblyExtension::version)
            .collect();
        let virtual_files = local_virtual_files(
            &config,
            extensions.iter().chain(task_extensions.iter()),
            &self.ah_lib,
        )?;

        let config_origin = |key: &str| key_origin(&config.provenance, &describe_scope, key);
        let runtime = PromptProgramRuntime::of_current_process();
        assemble(&AssemblyRequest {
            role,
            agent: self.agent,
            config: &config.resolved_json,
            extensions: &extensions,
            task_extensions: task_versions,
            per_task_options: &per_task,
            // `--role-with/--role-without` select for this launch's own role
            // only, and `extensions` already applies them; a CLI launch has no
            // task request naming other roles' selections.
            role_selections: &BTreeMap::new(),
            config_origin: &config_origin,
            ah_lib: &self.ah_lib,
            runtime: &runtime,
            // `None` only for a launch whose virtual files live on a remote
            // server (`local_virtual_files`): an `ah-db://` fragment then
            // refuses it, naming the server route that resolves one.
            virtual_files: virtual_files.as_ref(),
        })
    }

    /// This launch's `--role-with` / `--role-without` selections for `role`.
    fn role_selections(&self, role: &str) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let mut additions = Vec::new();
        for selection in &self.role_with_extras {
            let (selected, reference) = ah_extensions::role::parse_role_with(selection)
                .map_err(|error| anyhow::anyhow!(error))?;
            if selected == role {
                additions.push(reference);
            }
        }
        let mut removals = Vec::new();
        for selection in &self.role_without_extras {
            let (selected, extension) = ah_extensions::role::parse_role_without(selection)
                .map_err(|error| anyhow::anyhow!(error))?;
            if selected == role {
                removals.push(extension);
            }
        }
        Ok((additions, removals))
    }
}

/// The admin `ah-db://` virtual files the fragments of `extensions` name, as
/// a local launch reads them (`specs/Configuration.md` § "File references and
/// virtual files"; `specs/Enabled-Practices.md` § "Prompt assembly").
///
/// Virtual files live in the `config_files` table of the database that holds
/// the organization's configuration. A launch with no server configured runs
/// in the local, single-user deployment, whose organization is tenant zero and
/// whose database this machine's local server shares — the same database the
/// DB workspace layer of the launch's configuration is read from
/// (`crate::workspace_db_layer`, "No server configured"). There `$org`
/// resolves to tenant zero's organization scope and `$workspace` to the
/// enrolled workspace the configuration's DB workspace layer is keyed by; the
/// launch has no team or catalog repository, so a `$team` or `$repo` file is
/// absent and assembly refuses the fragment that names it. A machine without
/// a local database has no virtual files at all, and reading never creates
/// one.
///
/// A launch that names a remote server (`AH_REMOTE_SERVER`, a configured
/// `remote-server`, `AH_API_BASE_URL`) answers `None`: that server holds the
/// organization's virtual files and no client route reads them, so a fragment
/// that names one refuses the launch, naming `--server`, the route through
/// which that server assembles the prompt itself.
///
/// # Errors
///
/// When the local database cannot be opened or read.
fn local_virtual_files<'a>(
    config: &crate::config::ConfigResult,
    extensions: impl IntoIterator<Item = &'a ah_prompt_assembly::AssemblyExtension>,
    ah_lib: &ah_lib_loader::AhLib,
) -> anyhow::Result<Option<BTreeMap<String, String>>> {
    let extensions: Vec<&ah_prompt_assembly::AssemblyExtension> = extensions.into_iter().collect();
    if ah_prompt_assembly::virtual_files::virtual_fragment_references(extensions.iter().copied())
        .is_empty()
    {
        return Ok(Some(BTreeMap::new()));
    }
    let target = crate::rest_cli::RestTargetArgs::default();
    if !matches!(
        crate::rest_cli::resolve_target_endpoint(&target, &config.config),
        crate::rest_cli::TargetEndpoint::LocalDaemon
    ) {
        return Ok(None);
    }
    let path = ah_local_db::Database::default_daemon_path()
        .context("locating the local database the admin virtual files are read from")?;
    if !path.is_file() {
        return Ok(Some(BTreeMap::new()));
    }
    let workspace_key = config.db_workspace.as_ref().and_then(|layer| {
        matches!(
            layer.source,
            crate::workspace_db_layer::DbLayerSource::LocalDatabase(_)
        )
        .then(|| layer.workspace_id.clone())
    });
    let scope = ah_prompt_assembly::virtual_files::ScopeContext {
        org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        team_key: None,
        workspace_key,
        repo_key: None,
    };
    // Argument validation is synchronous and may itself run inside a runtime,
    // so the read runs on a short-lived thread with a runtime of its own, as
    // the DB workspace layer's read does.
    let files = std::thread::scope(|threads| {
        threads
            .spawn(|| -> anyhow::Result<BTreeMap<String, String>> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("building a runtime to read the admin virtual files")?;
                runtime.block_on(async {
                    let db = ah_local_db::Database::open_sqlite_path(&path, &Default::default())
                        .await
                        .with_context(|| {
                            format!("opening the local database {}", path.display())
                        })?;
                    ah_prompt_assembly::resolve_virtual_fragments(
                        extensions.iter().copied(),
                        &db,
                        scope,
                        ah_lib,
                    )
                    .await
                })
            })
            .join()
            .map_err(|_| anyhow::anyhow!("the admin virtual-file reader panicked"))
    })??;
    Ok(Some(files))
}

/// Read and verify a snapshot file.
fn read_snapshot(path: &std::path::Path) -> anyhow::Result<PromptSnapshot> {
    let json = std::fs::read_to_string(path)
        .with_context(|| format!("reading the prompt snapshot {}", path.display()))?;
    PromptSnapshot::from_json(&json)
        .with_context(|| format!("the prompt snapshot {}", path.display()))
}

/// The snapshot the process this one re-runs assembled for `role`, consumed
/// from [`PROMPT_SNAPSHOT_HANDOFF_ENV`].
///
/// The variable is removed whatever it holds, so nothing this process starts
/// inherits it. A handoff for another role is ignored rather than delivered:
/// it cannot be this launch's, and assembling afresh is the safe answer.
fn take_handoff(role: &str) -> anyhow::Result<Option<PromptSnapshot>> {
    let Some(path) = std::env::var_os(PROMPT_SNAPSHOT_HANDOFF_ENV) else {
        return Ok(None);
    };
    // Consumed at argument validation, before this launch starts any process
    // that reads the environment, as `crate::sandbox` consumes its
    // delegated-scope marker.
    std::env::remove_var(PROMPT_SNAPSHOT_HANDOFF_ENV);
    let snapshot = read_snapshot(std::path::Path::new(&path))
        .context("the prompt snapshot this launch handed to its re-run")?;
    Ok((snapshot.role == role).then_some(snapshot))
}

/// The per-task option selections of `--with name:key=value`, by Extension
/// name. A malformed selector is skipped here: the enablement resolution that
/// produced the task set already refused it.
fn per_task_options(with: &[String]) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut per_task: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for entry in with {
        if let Ok(selector) = ah_extensions::parse_with_selector(entry) {
            if !selector.options.is_empty() {
                per_task
                    .entry(selector.name().to_string())
                    .or_default()
                    .extend(selector.options);
            }
        }
    }
    per_task
}

/// Record a CLI-assembled snapshot for `session_id` in the local daemon's
/// database, when that session has a row there (a recorded or daemon-tracked
/// launch).
///
/// Best-effort, like the sub-session reporting setup that opens the same
/// database at the same point of the launch: a launch that has no ledger
/// (a bare top-level `ah claude --no-record`) has no session to record against,
/// and failing it for that would make the snapshot a precondition of every
/// launch rather than a record of one. A server-assembled snapshot is recorded
/// by the server and is never re-recorded here.
pub(crate) async fn record_local_snapshot(session_id: Option<&str>, snapshot: &PromptSnapshot) {
    let Some(session_id) = session_id else {
        return;
    };
    if let Err(error) = try_record_local_snapshot(session_id, snapshot).await {
        tracing::debug!(
            target: "ah::agent::prompt",
            session_id,
            error = %format!("{error:#}"),
            "prompt snapshot not recorded in the local ledger"
        );
    }
}

async fn try_record_local_snapshot(
    session_id: &str,
    snapshot: &PromptSnapshot,
) -> anyhow::Result<()> {
    let db_path = ah_local_db::Database::default_daemon_path()?;
    if !db_path.exists() {
        return Ok(());
    }
    if crate::daemon::direct_db_open::skip_direct_daemon_db_open("recording the prompt snapshot") {
        return Ok(());
    }
    // Best-effort, so bounded (`crate::run_sessions::LAUNCH_DATABASE_LOCK_WAIT`).
    let db = ah_local_db::Database::open_sqlite_path_with_migration_lock_wait(
        &db_path,
        &Default::default(),
        ah_local_db::MigrationLockWait::AtMost(crate::run_sessions::launch_database_lock_wait()),
    )
    .await?;
    let Some(org_id) =
        ah_local_db::SessionStore::tenant_id_for_session(db.pool(), session_id).await?
    else {
        return Ok(());
    };
    ah_local_db::PromptSnapshotStore::new(db.pool())
        .record(&ah_local_db::StoredPromptSnapshot {
            session_id: session_id.to_string(),
            org_id,
            role: snapshot.role.clone(),
            system_sha256: snapshot.system_sha256.clone(),
            snapshot: snapshot.to_json()?,
            created_at: chrono::Utc::now().timestamp_millis(),
        })
        .await?;
    Ok(())
}

// The module's only test needs the Linux daemon support
// (`RefusingDaemon`), so the module itself is Linux-only: on any other OS its
// `use super::*` would be unused and fail `clippy -D warnings`.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Under `AH_DAEMON_DB_DIRECT_OPEN=refuse`, while a daemon holds its
    /// instance lock, the prompt snapshot (best-effort) is not recorded in the
    /// daemon's database, which a direct open would map.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn under_refuse_the_prompt_snapshot_does_not_open_a_running_daemons_database() {
        let daemon = crate::daemon::direct_db_open::test_support::RefusingDaemon::start().await;
        let snapshot: PromptSnapshot = serde_json::from_value(serde_json::json!({
            "format": 1, "role": "worker", "tier": "full", "delivery": "append",
            "system_text": "system", "system_sha256": "00",
            "base_reference": "base", "role_reference": "role",
        }))
        .expect("a minimal prompt snapshot");
        record_local_snapshot(Some("a-session"), &snapshot).await;
        daemon.assert_untouched("record_local_snapshot");
    }
}
