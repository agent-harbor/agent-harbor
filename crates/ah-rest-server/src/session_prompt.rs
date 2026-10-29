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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_extras::EntitlementSource;
use ah_local_db::{Database, PromptSnapshotStore, StoredPromptSnapshot};
use ah_prompt_assembly::extensions::{load_extensions, role_extension_set};
use ah_prompt_assembly::origins::{key_origin, refuse_extension_base_prompt};
use ah_prompt_assembly::{AssemblyExtension, AssemblyRequest, PromptSnapshot, assemble};
use ah_rest_api_contract::{ExtrasRequest, Session};
use ah_workflows::prompt_program::PromptProgramRuntime;
use anyhow::Context as _;

use crate::extras_consume::PromptTaskSet;

/// The file name a session's snapshot is handed to its launcher under.
pub(crate) const PROMPT_SNAPSHOT_FILE_NAME: &str = "prompt-snapshot.json";

/// The role a session's labels name (`sdk.role`, else `role`), as the
/// session row records it.
fn session_role(session: &Session) -> Option<String> {
    let labels = &session.task.labels;
    labels
        .get("sdk.role")
        .or_else(|| labels.get("role"))
        .map(|role| role.trim().to_string())
        .filter(|role| !role.is_empty())
}

/// Resolve, record and return the session's prompt snapshot, or `None` when
/// the session gets no assembled prompt.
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
    extras_request: Option<&ExtrasRequest>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> anyhow::Result<Option<PromptSnapshot>> {
    let org_id = session
        .org_id
        .clone()
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
    let store = PromptSnapshotStore::new(db.pool());
    if let Some(recorded) = store.get(&org_id, session_id).await? {
        return PromptSnapshot::from_json(&recorded.snapshot)
            .map(Some)
            .with_context(|| format!("the recorded prompt snapshot of session {session_id}"));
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
            record(&store, &org_id, session_id, &snapshot).await?;
            return Ok(Some(snapshot));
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
    let scope = crate::config::session_config_scope(db, &org_id, session_id)
        .await
        .context("reading the session's configuration scope")?
        .unwrap_or_else(|| ah_local_db::SessionConfigScope {
            org_id: org_id.clone(),
            team_id: None,
            workspace_uid: None,
            repo_key: None,
        });
    let source = match parent_snapshot {
        Some((parent_id, parent)) => Source::Inherited {
            parent_id,
            parent: Box::new(parent),
        },
        None => {
            let extension_store = extension_store();
            let task = crate::extras_consume::resolve_prompt_task_set(
                db,
                &scope,
                extras_request,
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
    let agent = session.agent.agent.software;
    let Some(prepared) = blocking(move || prepare(source, role)).await? else {
        return Ok(None);
    };
    let virtual_files = ah_prompt_assembly::resolve_virtual_fragments(
        prepared.extensions.iter().chain(prepared.task_extensions.iter()),
        db.pool(),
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
    record(&store, &org_id, session_id, &snapshot).await?;
    Ok(Some(snapshot))
}

/// The Extension store sessions resolve Extension names in.
fn extension_store() -> ah_extras::builtin::InstalledWithBuiltins {
    ah_extras::builtin::InstalledWithBuiltins::with_default_ah_lib(
        ah_extras::store::extras_store_roots(),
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
        Source::Inherited { parent_id, parent } => {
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

/// Describe where a fresh session's Extension `name` came from: the task
/// request's selection for `role` when it names `name`, else the task's own
/// enablement.
fn fresh_origin(task: &PromptTaskSet, role: &str, name: &str) -> String {
    let role_selected = task.roles.get(role).is_some_and(|selection| {
        selection
            .with
            .iter()
            .any(|reference| ah_extras::store::ref_name(reference) == name)
    });
    if role_selected {
        return format!("extras.roles.{role}.with {name} (task request)");
    }
    let describe_scope = |scope: config_core::Scope| format!("{} scope", scope.policy_tag());
    ah_extras::enablement::describe_enablement_origin(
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
            Source::Inherited { parent_id, parent } => {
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
                    role: &self.role,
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
                    role: &self.role,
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

/// Record `snapshot` for `session_id`, keeping a snapshot recorded first.
async fn record(
    store: &PromptSnapshotStore<'_>,
    org_id: &str,
    session_id: &str,
    snapshot: &PromptSnapshot,
) -> anyhow::Result<()> {
    store
        .record(&StoredPromptSnapshot {
            session_id: session_id.to_string(),
            org_id: org_id.to_string(),
            role: snapshot.role.clone(),
            system_sha256: snapshot.system_sha256.clone(),
            snapshot: snapshot.to_json()?,
            created_at: chrono::Utc::now().timestamp_millis(),
        })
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
