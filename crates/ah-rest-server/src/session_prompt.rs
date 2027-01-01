// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session prompt assembly on the server's spawn paths
//! (`specs/Enabled-Practices.md` § "Prompt assembly", milestone EP2).
//!
//! Every session the task executor launches with a role — a task session whose
//! labels name one, an SDK or workflow sub-session, a reviewer the review loop
//! spawns, a fork, a resumed session — gets its prompt here, through the same
//! [`ah_prompt_assembly::assemble`] the CLI launchers call. The snapshot is
//! recorded once per session (`session_prompt_snapshots`) and handed to the
//! launched `ah` process with `--prompt-snapshot`, which delivers it verbatim.
//! A session placed on an organization's executor is assembled when it is
//! placed, before its row exists ([`placement_prompt_snapshot`]), and its
//! snapshot is recorded in the transaction that places it
//! (`crate::hosted_placement::place_session`).
//!
//! Which snapshot a session gets:
//!
//! * **already recorded** (a relaunch or resume of the same session): reused;
//! * **a fork** (`forked_from`): the parent's snapshot, byte for byte, so the
//!   fork's system prefix matches its parent's and the provider-side prompt
//!   cache is reused;
//! * **a sub-session** (a parent in `parent_session_ids` has a snapshot): its
//!   own role's prompt, assembled from the parent's configuration snapshot and
//!   task Extension set, with the parent's Extension versions pinned, its
//!   per-task option selections, its task request's selection for the
//!   sub-session's role and the virtual files it read — so a practice
//!   disabled, an option changed or a virtual file edited after the parent
//!   started does not change what reaches it;
//! * **otherwise**: assembled from the session's own configuration (its
//!   organization, team, workspace and repository layers), the Extension set
//!   its task resolves to and the task request's selection for its role
//!   (`extras.roles.<role>.with/without`, with the role's options layered over
//!   the task's), the same selection its role's Extensions are materialized
//!   from.
//!
//! A fragment that names an admin `ah-db://` virtual file is read from the
//! server's `config_files` at the session's scope before assembly
//! ([`ah_prompt_assembly::resolve_virtual_fragments`]); a missing one refuses
//! the launch. Loading Extensions and assembling run on the blocking pool.
//!
//! A session without a role, an execution session (`script`, `workflow`) and a
//! role the registry does not know (the SDK's `coordinator` and `synthesizer`
//! have no prompt) get no assembled prompt, as before. Delegated Agent Layer
//! sessions never come here: their locked template stays as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_extensions::EntitlementSource;
use ah_local_db::{Database, PromptSnapshotStore, StoredPromptSnapshot};
use ah_prompt_assembly::extensions::{load_extensions, role_extension_set};
use ah_prompt_assembly::origins::{key_origin, refuse_extension_base_prompt};
use ah_prompt_assembly::{AssemblyExtension, AssemblyRequest, PromptSnapshot, assemble};
use ah_rest_api_contract::{ExtensionsRequest, Session};
use ah_workflows::prompt_program::PromptProgramRuntime;
use anyhow::Context as _;

use crate::extensions_consume::PromptTaskSet;
use ah_extensions::floor::ref_identity;
use ah_extensions::third_party::{self, Help, SetOf};
use config_core::provenance::Provenance;

/// The file name a session's snapshot is handed to its launcher under.
pub(crate) const PROMPT_SNAPSHOT_FILE_NAME: &str = "prompt-snapshot.json";

/// The role a session's labels name (`sdk.role`, else `role`), as the
/// session row records it.
fn session_role(session: &Session) -> Option<String> {
    role_from_labels(&session.task.labels)
}

/// The role `labels` name (`sdk.role`, else `role`).
pub(crate) fn role_from_labels(
    labels: &std::collections::HashMap<String, String>,
) -> Option<String> {
    labels
        .get("sdk.role")
        .or_else(|| labels.get("role"))
        .map(|role| role.trim().to_string())
        .filter(|role| !role.is_empty())
}

/// Whether a session placed with `labels`, running `agent`, will certainly
/// get an assembled prompt, as far as its creation can tell without its
/// configuration: its role is a built-in one (`ah-lib/roles/`), it is not an
/// execution session, and its agent is an agent rather than the manager
/// harness (which orchestrates sub-sessions and receives no Agent Harbor
/// instructions of its own). A deployment's own `[prompts.roles.<name>]` roles
/// are known only once the session's configuration is resolved, at dispatch.
pub(crate) fn certainly_assembles(
    labels: &std::collections::HashMap<String, String>,
    agent: &str,
) -> bool {
    agent != ah_executor_control_proto::MANAGER_HARNESS_AGENT
        && role_from_labels(labels).is_some_and(|role| {
            !crate::handlers::sdk::EXECUTION_ROLES.contains(&role.as_str())
                && ah_prompt_assembly::role::BUILT_IN_ROLES.contains(&role.as_str())
        })
}

/// The agent whose channels the session's prompt is delivered on: the ACP
/// bridge when the session runs an external ACP agent (`ah acp client`, which
/// has no system-prompt channel, so the snapshot records the `assembly`
/// delivery: the system text rides the first user turn), else the session's
/// agent.
pub(crate) fn launched_agent(session: &Session) -> ah_domain_types::AgentSoftware {
    if session.agent.acp_stdio_launch_command.is_some() {
        ah_domain_types::AgentSoftware::Acp
    } else {
        session.agent.agent.software
    }
}

/// Resolve, record and return the session's prompt snapshot, or `None` when
/// the session gets no assembled prompt. The session's configuration scope
/// is read from its row.
///
/// # Errors
///
/// Every assembly failure (a missing or empty base prompt, a missing fragment,
/// a failing prompt program, an unresolved option, a parent's Extension version
/// that is no longer installed) and a database failure. The executor refuses
/// the launch on any of them, recording the error on the session: a launch
/// with its instructions silently dropped is the failure assembly exists to
/// prevent.
pub(crate) async fn session_prompt_snapshot(
    db: &Database,
    session_id: &str,
    session: &Session,
    // The configuration inputs of the task the executor launches
    // (`crate::task_config`), which a fresh assembly resolves from.
    task: Option<&crate::task_config::TaskConfigInputs>,
    extensions_request: Option<&ExtensionsRequest>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> anyhow::Result<Option<PromptSnapshot>> {
    let org_id = session
        .org_id
        .clone()
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
    let Some((snapshot, recorded)) = resolve_session_prompt(
        db,
        &org_id,
        session_id,
        session,
        ScopeSource::Recorded,
        task,
        extensions_request,
        entitlement,
    )
    .await?
    else {
        return Ok(None);
    };
    if !recorded {
        record(
            &PromptSnapshotStore::for_database(db),
            &org_id,
            session_id,
            &snapshot,
        )
        .await?;
    }
    Ok(Some(snapshot))
}

/// The prompt snapshot of a session that is about to be placed on an
/// organization's executor (`crate::hosted_placement::place_session`), or
/// `None` when it gets no assembled prompt: resolved exactly as
/// [`session_prompt_snapshot`] resolves it, in organization `org_id`, at the
/// configuration `scope` the session will have, but NOT recorded. The session
/// has no row yet; the placement records the snapshot (with
/// [`stored_snapshot`]) in the transaction that writes the session's row and
/// its placement, so a placement never exists without the prompt it was
/// assembled with and a dispatch — the first, or one recovered after a
/// restart — reads it instead of assembling again.
///
/// # Errors
///
/// As [`session_prompt_snapshot`].
pub(crate) async fn placement_prompt_snapshot(
    db: &Database,
    org_id: &str,
    session_id: &str,
    session: &Session,
    scope: ah_local_db::SessionConfigScope,
    extensions_request: Option<&ExtensionsRequest>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> anyhow::Result<Option<PromptSnapshot>> {
    Ok(resolve_session_prompt(
        db,
        org_id,
        session_id,
        session,
        ScopeSource::Given(scope),
        None,
        extensions_request,
        entitlement,
    )
    .await?
    .map(|(snapshot, _recorded)| snapshot))
}

/// The recorded snapshot of `session_id` in `org_id`, if any, verified.
///
/// # Errors
///
/// A database failure, and a recorded document that does not verify.
pub(crate) async fn recorded_prompt_snapshot(
    db: &Database,
    org_id: &str,
    session_id: &str,
) -> anyhow::Result<Option<PromptSnapshot>> {
    let Some(recorded) = PromptSnapshotStore::for_database(db).get(org_id, session_id).await?
    else {
        return Ok(None);
    };
    PromptSnapshot::from_json(&recorded.snapshot)
        .map(Some)
        .with_context(|| format!("the recorded prompt snapshot of session {session_id}"))
}

/// Where a session's configuration scope comes from.
enum ScopeSource {
    /// The session's row (`crate::config::session_config_scope`).
    Recorded,
    /// The scope the caller knows the session will have: a session that is
    /// assembled before its row exists.
    Given(ah_local_db::SessionConfigScope),
}

/// The session's prompt snapshot and whether it is already recorded, or
/// `None` when the session gets no assembled prompt.
#[allow(clippy::too_many_arguments)]
async fn resolve_session_prompt(
    db: &Database,
    org_id: &str,
    session_id: &str,
    session: &Session,
    scope_source: ScopeSource,
    task: Option<&crate::task_config::TaskConfigInputs>,
    extensions_request: Option<&ExtensionsRequest>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> anyhow::Result<Option<(PromptSnapshot, bool)>> {
    let org_id = org_id.to_string();
    let store = PromptSnapshotStore::for_database(db);
    if let Some(recorded) = recorded_prompt_snapshot(db, &org_id, session_id).await? {
        return Ok(Some((recorded, true)));
    }

    let Some(role) = session_role(session) else {
        return Ok(None);
    };
    if crate::handlers::sdk::EXECUTION_ROLES.contains(&role.as_str()) {
        return Ok(None);
    }

    // A fork has its parent's role and reuses its parent's expanded prompt
    // byte for byte.
    if let Some(fork) = session.forked_from.as_ref() {
        if let Some(parent) = store.get(&org_id, &fork.parent_session_id).await? {
            let snapshot = PromptSnapshot::from_json(&parent.snapshot).with_context(|| {
                format!(
                    "the prompt snapshot of session {}, which session {session_id} forks",
                    fork.parent_session_id
                )
            })?;
            return Ok(Some((snapshot, false)));
        }
    }

    // A sub-session inherits its parent's configuration snapshot, task
    // Extension set and Extension versions, and assembles its own role's
    // prompt from them.
    let mut parent_snapshot = None;
    for parent_id in &session.parent_session_ids {
        if let Some(parent) = store.get(&org_id, parent_id).await? {
            let snapshot = PromptSnapshot::from_json(&parent.snapshot).with_context(|| {
                format!("the prompt snapshot of session {parent_id}, the parent of {session_id}")
            })?;
            parent_snapshot = Some((parent_id.clone(), snapshot));
            break;
        }
    }

    // The session's configuration scope: its own layers when it assembles
    // afresh, and in every case the scope its `ah-db://` virtual files are read
    // at.
    let scope = match scope_source {
        ScopeSource::Given(scope) => scope,
        ScopeSource::Recorded => crate::config::session_config_scope(db, &org_id, session_id)
            .await
            .context("reading the session's configuration scope")?
            .unwrap_or_else(|| ah_local_db::SessionConfigScope {
                org_id: org_id.clone(),
                team_id: None,
                workspace_uid: None,
                repo_key: None,
            }),
    };
    let source = match parent_snapshot {
        Some((parent_id, parent)) => {
            let own = crate::extensions_consume::merged_config_for_session(db, &scope, task, None)
                .await
                .context("reading the session's own configuration")?;
            Source::Inherited {
                parent_id,
                parent: Box::new(parent),
                own: Box::new(own.provenance),
            }
        }
        None => {
            let extension_store = extension_store();
            let task = crate::extensions_consume::resolve_prompt_task_set(
                db,
                &scope,
                task,
                extensions_request,
                &extension_store,
                entitlement,
            )
            .await?;
            Source::Fresh {
                task: Box::new(task),
            }
        }
    };

    // Loading Extensions captures their payloads and assembling runs prompt
    // programs: file and process work that blocks, so it runs on the blocking
    // pool, as Extension materialization's blocking work does, and never on an
    // async worker (a prompt program may take up to its deadline).
    let agent = launched_agent(session);
    let Some(prepared) = blocking(move || prepare(source, role)).await? else {
        return Ok(None);
    };
    let virtual_files = ah_prompt_assembly::resolve_virtual_fragments(
        prepared.extensions.iter().chain(prepared.task_extensions.iter()),
        db,
        ah_prompt_assembly::virtual_files::ScopeContext {
            org_id: scope.org_id.clone(),
            team_key: scope.team_id.clone(),
            workspace_key: scope.workspace_uid.clone(),
            repo_key: scope.repo_key.clone(),
        },
        &ah_lib_loader::AhLib::new_quiet(None, None),
    )
    .await
    .context("reading the admin virtual files the session's prompt fragments name")?;
    let snapshot = blocking(move || prepared.assemble(agent, virtual_files)).await?;
    Ok(Some((snapshot, false)))
}

/// The Extension store sessions resolve Extension names in.
fn extension_store() -> ah_extensions::builtin::InstalledWithBuiltins {
    ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
        ah_extensions::store::extensions_store_roots(),
    )
}

/// Run blocking work on the blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .context("the prompt assembly worker failed")?
}

/// Where a session's configuration and task Extension set come from.
enum Source {
    /// A sub-session: its parent's recorded snapshot.
    Inherited {
        parent_id: String,
        parent: Box<PromptSnapshot>,
        /// Where the session's own configuration names what.
        own: Box<Provenance>,
    },
    /// Any other session: its own database layers and task set.
    Fresh { task: Box<PromptTaskSet> },
}

/// Everything assembly reads except the virtual files, which are read from
/// the database in between.
struct Prepared {
    role: String,
    source: Source,
    /// The role's resolved Extension set, loaded.
    extensions: Vec<AssemblyExtension>,
    /// The task's Extension set, loaded (a fresh session only: a sub-session
    /// records its parent's versions).
    task_extensions: Vec<AssemblyExtension>,
}

/// Resolve the role's Extension set from `source` and load it. `None` when
/// the configuration does not know the role (it gets no assembled prompt).
fn prepare(source: Source, role: String) -> anyhow::Result<Option<Prepared>> {
    let extension_store = extension_store();
    let (extensions, task_extensions) = match &source {
        Source::Inherited {
            parent_id,
            parent,
            own,
        } => {
            if ah_prompt_assembly::role::resolve_role(&role, &parent.config).is_err() {
                return Ok(None);
            }
            let task_set: Vec<String> =
                parent.task_extensions.iter().map(|version| version.name.clone()).collect();
            // The selection the parent's task request made for THIS role
            // (`extras.roles.<role>`), recorded in the parent's snapshot.
            let selection = parent.role_selections.get(&role).cloned().unwrap_or_default();
            let role_set = role_extension_set(
                &role,
                &task_set,
                &parent.config,
                &selection.with,
                &selection.without,
                &extension_store,
            );
            let inherited_origin = |name: &str| {
                parent
                    .extensions
                    .iter()
                    .find(|extension| extension.version.name == name)
                    .map(|extension| {
                        format!("{} (inherited from session {parent_id})", extension.origin)
                    })
                    .unwrap_or_else(|| format!("inherited from session {parent_id}"))
            };
            // The parent's per-task option selections and this role's own
            // ride its snapshot, beside the stored values its configuration
            // sections carry. An Extension only this role's selection names
            // was not assembled by the parent, so it has no pinned version and
            // is loaded as installed.
            let extensions = load_extensions(
                &role_set.effective,
                &extension_store,
                &parent.config,
                &selection.options_over(&parent.extension_options),
                &inherited_origin,
                &parent.recorded_versions(),
            )?;
            // The snapshot doesn't record who named an Extension for a role. The
            // parent was asked about the task's set and its request.
            let asked_about =
                task_set.iter().chain(&selection.with).map(|reference| ref_identity(reference));
            refuse_third_party_prompt_programs(
                own,
                Some(&asked_about.collect()),
                &task_set,
                &role_set.effective,
                &extensions,
                &extension_store,
            )?;
            (extensions, Vec::new())
        }
        Source::Fresh { task } => {
            if ah_prompt_assembly::role::resolve_role(&role, &task.merged).is_err() {
                return Ok(None);
            }
            refuse_extension_base_prompt(&task.provenance)?;
            let origin = |name: &str| fresh_origin(task, &role, name);
            // The task request's selection for this role
            // (`extras.roles.<role>`), applied on top of the configuration's
            // `[roles.<role>]` and `[[review_agents]]`, with its options layered
            // over the task's as materialization layers them.
            let selection = task.roles.get(&role).cloned().unwrap_or_default();
            let role_set = role_extension_set(
                &role,
                &task.session_extras,
                &task.merged,
                &selection.with,
                &selection.without,
                &extension_store,
            );
            let extensions = load_extensions(
                &role_set.effective,
                &extension_store,
                &task.merged,
                &selection.options_over(&task.per_task),
                &origin,
                &BTreeMap::new(),
            )?;
            refuse_third_party_prompt_programs(
                &task.provenance,
                None,
                &task.session_extras,
                &role_set.effective,
                &extensions,
                &extension_store,
            )?;
            let task_extensions = load_extensions(
                &task.session_extras,
                &extension_store,
                &task.merged,
                &task.per_task,
                &origin,
                &BTreeMap::new(),
            )?;
            (extensions, task_extensions)
        }
    };
    Ok(Some(Prepared {
        role,
        source,
        extensions,
        task_extensions,
    }))
}

/// Refuse to assemble a prompt that a third-party Extension has a program for:
/// this process would run it, without a sandbox. `extensions` are those of
/// `role_set`, loaded in its order; `task_set` is the task's own set. When the
/// sets come from another session, one that neither `resolution` nor
/// `asked_about` names counts as third-party.
fn refuse_third_party_prompt_programs(
    resolution: &Provenance,
    asked_about: Option<&BTreeSet<String>>,
    task_set: &[String],
    role_set: &[String],
    extensions: &[AssemblyExtension],
    store: &ah_extensions::builtin::InstalledWithBuiltins,
) -> anyhow::Result<()> {
    let mut found = Vec::new();
    for (reference, extension) in role_set.iter().zip(extensions) {
        if third_party::has_a_prompt_program(&extension.manifest) {
            let set = if task_set.contains(reference) {
                SetOf::Session
            } else {
                SetOf::Role
            };
            let one = [reference.as_str()];
            let installed = store.installed();
            let mut its = third_party::third_party_extensions(resolution, one, set, installed);
            if let Some(asked_about) = asked_about.filter(|_| its.is_empty()) {
                its = third_party::extensions_nobody_names(resolution, one, asked_about, installed);
            }
            found.extend(its);
        }
    }
    third_party::refuse(found, third_party::PROGRAM_NOT_LIMITED, Help::NewTask)?;
    Ok(())
}

/// Describe where a fresh session's Extension `name` came from: the task
/// request's selection for `role` when it names `name`, else the task's own
/// enablement.
fn fresh_origin(task: &PromptTaskSet, role: &str, name: &str) -> String {
    let role_selected = task.roles.get(role).is_some_and(|selection| {
        selection
            .with
            .iter()
            .any(|reference| ah_extensions::store::ref_name(reference).as_deref() == Some(name))
    });
    if role_selected {
        return format!("extras.roles.{role}.with {name} (task request)");
    }
    let describe_scope = |scope: config_core::Scope| format!("{} scope", scope.policy_tag());
    ah_extensions::enablement::describe_enablement_origin(
        name,
        &task.provenance,
        &task.with_refs,
        &task.without,
        &describe_scope,
    )
}

impl Prepared {
    /// Assemble the prepared session's prompt with the `virtual_files` read
    /// for its fragments.
    fn assemble(
        self,
        agent: ah_domain_types::AgentSoftware,
        virtual_files: BTreeMap<String, String>,
    ) -> anyhow::Result<PromptSnapshot> {
        let ah_lib = ah_lib_loader::AhLib::new_quiet(None, None);
        let runtime = PromptProgramRuntime::of_current_process();
        match &self.source {
            Source::Inherited {
                parent_id, parent, ..
            } => {
                // A virtual file the parent read is inherited as it read it;
                // one only this role's set names is read now.
                let mut files = virtual_files;
                files.extend(
                    parent
                        .virtual_files
                        .iter()
                        .map(|(reference, content)| (reference.clone(), content.clone())),
                );
                let config_origin = |key: &str| {
                    parent
                        .config_origins
                        .get(key)
                        .map(|origin| format!("{origin} (inherited from session {parent_id})"))
                };
                Ok(assemble(&AssemblyRequest {
                    role: Some(&self.role),
                    agent,
                    config: &parent.config,
                    extensions: &self.extensions,
                    task_extensions: parent.task_extensions.clone(),
                    per_task_options: &parent.extension_options,
                    role_selections: &parent.role_selections,
                    config_origin: &config_origin,
                    ah_lib: &ah_lib,
                    runtime: &runtime,
                    virtual_files: Some(&files),
                })?)
            }
            Source::Fresh { task } => {
                let describe_scope =
                    |scope: config_core::Scope| format!("{} scope", scope.policy_tag());
                let config_origin = |key: &str| key_origin(&task.provenance, &describe_scope, key);
                Ok(assemble(&AssemblyRequest {
                    role: Some(&self.role),
                    agent,
                    config: &task.merged,
                    extensions: &self.extensions,
                    task_extensions: self
                        .task_extensions
                        .iter()
                        .map(AssemblyExtension::version)
                        .collect(),
                    per_task_options: &task.per_task,
                    role_selections: &task.roles,
                    config_origin: &config_origin,
                    ah_lib: &ah_lib,
                    runtime: &runtime,
                    virtual_files: Some(&virtual_files),
                })?)
            }
        }
    }
}

/// The row that records `snapshot` for `session_id` of `org_id`.
///
/// # Errors
///
/// When the snapshot cannot be encoded.
pub(crate) fn stored_snapshot(
    org_id: &str,
    session_id: &str,
    snapshot: &PromptSnapshot,
) -> anyhow::Result<StoredPromptSnapshot> {
    Ok(StoredPromptSnapshot {
        session_id: session_id.to_string(),
        org_id: org_id.to_string(),
        role: snapshot.role.clone(),
        system_sha256: snapshot.system_sha256.clone(),
        snapshot: snapshot.to_json()?,
        created_at: chrono::Utc::now().timestamp_millis(),
    })
}

/// Record `snapshot` for `session_id`, keeping a snapshot recorded first.
async fn record(
    store: &PromptSnapshotStore<'_>,
    org_id: &str,
    session_id: &str,
    snapshot: &PromptSnapshot,
) -> anyhow::Result<()> {
    store
        .record(&stored_snapshot(org_id, session_id, snapshot)?)
        .await
        .with_context(|| format!("recording the prompt snapshot of session {session_id}"))?;
    Ok(())
}

/// Write `snapshot` into the session's private launch directory and answer the
/// path the launcher reads it from.
///
/// # Errors
///
/// When the directory cannot be prepared or the file cannot be written.
pub(crate) fn write_snapshot_file(
    dir: &Path,
    snapshot: &PromptSnapshot,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("prepare {} for the prompt snapshot", dir.display()))?;
    let path = dir.join(PROMPT_SNAPSHOT_FILE_NAME);
    std::fs::write(&path, snapshot.to_json()?)
        .with_context(|| format!("write the prompt snapshot {}", path.display()))?;
    Ok(path)
}
