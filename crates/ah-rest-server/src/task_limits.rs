// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits a task puts on its sessions, and the one check every way of
//! starting work in a task passes (`specs/Task-Orchestration-SDK.md`
//! § "A task with limits of its own").
//!
//! A task's limits are the hidden paths, the read-only paths (a read-only
//! workspace included) and the tool allow-list it was created with.
//! [`refuse_work_without_the_tasks_limits`] refuses work that would run
//! without one of them and names it. What the task was created with is read
//! from its execution contract, which outlives the task's sessions; new work
//! is also held to what the task's stored sessions record.

use std::collections::{BTreeMap, BTreeSet};

use ah_local_db::models::{SessionRecord, SessionStore};
use ah_local_db::{Database, ImportedSessions, TaskId, TenantContext};
use ah_rest_api_contract::{CreateTaskRequest, FieldOrigin, SandboxConfig};

use crate::error::{ServerError, ServerResult};

const HIDDEN_PATHS: &str = "sandbox.blacklist-paths";
const READ_ONLY_PATHS: &str = "sandbox.ro-paths";
const READ_ONLY_WORKSPACE: &str = "sandbox.read-only-workspace";
const ALLOWED_TOOLS: &str = "allowedTools (the tool allow-list)";
const UNREADABLE_SANDBOX: &str = "sandbox (a stored one that cannot be read)";
const DELETED_ANCESTOR: &str = "the limits of a session it comes from, which was deleted";

/// The contract origins that record a limit the contract's fields do not
/// hold, because it is launch input and not a profile field.
const LAUNCH_INPUT_LIMITS: [(&str, &str, &str); 2] = [
    (
        "launch.sandbox.ro-paths",
        "CreateTaskRequest.sandbox.ro-paths",
        READ_ONLY_PATHS,
    ),
    (
        "launch.allowed-tools",
        "CreateTaskRequest.allowedTools",
        ALLOWED_TOOLS,
    ),
];

/// Limits by the name a refusal gives them.
type Limits = BTreeSet<&'static str>;

/// How work enters a task, which decides what it would run without.
pub(crate) enum Entry<'a> {
    /// New work the task's token or graph starts, or work placed where no
    /// launch carries a limit: it is given none.
    New(&'a str),
    /// A session a caller adds to the task.
    Added {
        /// The workspace the caller names for it.
        workspace: Option<&'a str>,
        /// The task's recorded workspace.
        task_workspace: Option<&'a str>,
        /// The workspaces are paths on an executor, compared as written.
        on_executor: bool,
    },
    /// The launch, relaunch or branch of a stored session, which runs under
    /// what that session records. One without a task is held to the limits of
    /// the sessions it comes from.
    Stored(&'a str, &'a SessionRecord),
    /// A continuation of a stored session on an executor, whose resume
    /// carries no limit.
    Continuation(&'a SessionRecord),
}

/// Refuse work that would run without a limit of its task, naming every such
/// limit.
///
/// `contracts` holds the execution contracts and `sessions` the session rows;
/// they are one database except in an executor given its own.
pub(crate) async fn refuse_work_without_the_tasks_limits(
    contracts: &Database,
    sessions: &Database,
    tenant: &TenantContext,
    task_id: Option<&str>,
    entry: Entry<'_>,
) -> ServerResult<()> {
    let created_with = match task_id {
        Some(task_id) => contract_limits(contracts, tenant, task_id).await?,
        None => Limits::new(),
    };
    let (what, lost) = match &entry {
        Entry::Stored(what, record) => {
            let carried = recorded_limits(record);
            let mut lost: Limits = created_with.difference(&carried).copied().collect();
            // One without a task is held to the sessions it comes from. Their
            // rows are read from `contracts` too: an executor's own database
            // may not read which sessions were imported.
            if record.task_id.is_none() {
                let above = limits_it_comes_from(contracts, contracts, tenant, record).await?;
                lost.extend(above.difference(&carried));
            }
            lost.extend(carried.get(UNREADABLE_SANDBOX).copied());
            (*what, lost)
        }
        Entry::New(_) | Entry::Added { .. } | Entry::Continuation(_) => {
            let mut lost = created_with;
            if let Some(task_id) = task_id {
                let stored = SessionStore::for_database(sessions, tenant)
                    .list_by_task(&TaskId(task_id.to_string()))
                    .await?;
                lost.extend(stored.iter().flat_map(recorded_limits));
            }
            match &entry {
                Entry::New(what) => (*what, lost),
                Entry::Continuation(record) => {
                    lost.extend(limits_it_comes_from(contracts, sessions, tenant, record).await?);
                    lost.extend(recorded_limits(record));
                    ("a continuation on an executor", lost)
                }
                _ => ("a session added to the task", lost),
            }
        }
    };
    if !lost.is_empty() {
        let lost = lost.into_iter().collect::<Vec<_>>().join(", ");
        return Err(ServerError::BadRequest(format!(
            "{lost}: {what} is refused, because it would run without this limit of its task; \
             start the work as a task of its own that names the limit"
        )));
    }
    match entry {
        Entry::Added {
            workspace: Some(workspace),
            task_workspace,
            on_executor,
        } if !task_workspace.is_some_and(|task| lies_inside(workspace, task, on_executor)) => {
            Err(ServerError::BadRequest(format!(
                "workspace_path '{workspace}' is outside the workspace of the task the session \
                 is added to; name a path inside it, or start a task of its own there"
            )))
        }
        _ => Ok(()),
    }
}

/// The contract origins to record for the limits `request` names that the
/// contract's fields do not hold ([`LAUNCH_INPUT_LIMITS`]).
pub(crate) fn launch_input_origins(request: &CreateTaskRequest) -> Vec<(String, Vec<FieldOrigin>)> {
    let mut named = request.sandbox.as_ref().map(sandbox_limits).unwrap_or_default();
    if request.allowed_tools.is_some() {
        named.insert(ALLOWED_TOOLS);
    }
    LAUNCH_INPUT_LIMITS
        .into_iter()
        .filter(|(_, _, limit)| named.contains(limit))
        .map(|(origin, field, _)| {
            let field = field.to_string();
            (origin.to_string(), vec![FieldOrigin::Inline { field }])
        })
        .collect()
}

/// The limits the task was created with; none for a task that has no
/// contract.
async fn contract_limits(
    contracts: &Database,
    tenant: &TenantContext,
    task_id: &str,
) -> ServerResult<Limits> {
    let org_id = tenant.org_id();
    let Some(contract) =
        crate::admission::contract_for_task(contracts, org_id.as_ref(), task_id).await?
    else {
        return Ok(Limits::new());
    };
    let origins: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&contract.stored.origins).map_err(|error| {
            ServerError::Internal(format!(
                "the origins of execution contract {} cannot be read: {error}",
                contract.id
            ))
        })?;
    let mut limits = contract
        .contract
        .fields
        .sandbox
        .as_ref()
        .map(sandbox_limits)
        .unwrap_or_default();
    limits.extend(
        LAUNCH_INPUT_LIMITS
            .iter()
            .filter(|(origin, _, _)| origins.contains_key(*origin))
            .map(|(_, _, limit)| *limit),
    );
    Ok(limits)
}

/// The limits among `sandbox`'s keys.
fn sandbox_limits(sandbox: &SandboxConfig) -> Limits {
    [
        (!sandbox.blacklist_paths.is_empty(), HIDDEN_PATHS),
        (!sandbox.ro_paths.is_empty(), READ_ONLY_PATHS),
        (
            sandbox.read_only_workspace == Some(true),
            READ_ONLY_WORKSPACE,
        ),
    ]
    .into_iter()
    .filter_map(|(named, limit)| named.then_some(limit))
    .collect()
}

/// The limits a stored session records. A sandbox that cannot be read is one
/// of its own, since what it held is not known.
fn recorded_limits(record: &SessionRecord) -> Limits {
    let Some(raw) = record.runtime_config.as_deref().filter(|raw| !raw.trim().is_empty()) else {
        return Limits::new();
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Limits::from([UNREADABLE_SANDBOX]);
    };
    let mut limits = match config.get("sandbox").filter(|sandbox| !sandbox.is_null()) {
        None => Limits::new(),
        Some(sandbox) => match serde_json::from_value::<SandboxConfig>(sandbox.clone()) {
            Ok(sandbox) => sandbox_limits(&sandbox),
            Err(_) => Limits::from([UNREADABLE_SANDBOX]),
        },
    };
    if config.get("allowed_tools").is_some_and(|tools| !tools.is_null()) {
        limits.insert(ALLOWED_TOOLS);
    }
    limits
}

/// The limits of the sessions `source`, or a continuation of it, comes from,
/// besides `source` itself.
///
/// A continuation that ran on a person's machine and an imported session record
/// no limit of their own. So every session `source` continues is read, each
/// with its task, and above an imported one every session the server records
/// it as descending from (a fork or a sub-agent of a session is imported with a
/// link to it). One of those above an import that has no row any more is a
/// limit of its own, since what it held is not known.
async fn limits_it_comes_from(
    contracts: &Database,
    sessions: &Database,
    tenant: &TenantContext,
    source: &SessionRecord,
) -> ServerResult<Limits> {
    let org_id = tenant.org_id().as_str();
    let store = SessionStore::for_database(sessions, tenant);
    let mut limits = Limits::new();
    let mut visited = BTreeSet::from([source.id.clone()]);
    let mut pending = vec![(source.clone(), false)];
    while let Some((record, above_import)) = pending.pop() {
        let above_import = above_import || {
            let mut tx = sessions.begin_tenant_tx(org_id).await?;
            let imported = ImportedSessions::get(tx.as_mut(), org_id, &record.id).await?;
            tx.commit().await.map_err(ah_local_db::Error::from)?;
            imported.is_some()
        };
        let lineage = if above_import {
            crate::admission::recorded_lineage(&record).map_err(ServerError::Internal)?
        } else {
            record.continues_from.iter().cloned().collect()
        };
        for id in lineage {
            if !visited.insert(id.clone()) {
                continue;
            }
            let Some(ancestor) = store.get(&id).await? else {
                if above_import {
                    limits.insert(DELETED_ANCESTOR);
                }
                continue;
            };
            limits.extend(recorded_limits(&ancestor));
            if let Some(task_id) = ancestor.task_id.as_deref() {
                limits.extend(contract_limits(contracts, tenant, task_id).await?);
                let stored = store.list_by_task(&TaskId(task_id.to_string())).await?;
                limits.extend(stored.iter().flat_map(recorded_limits));
            }
            pending.push((ancestor, above_import));
        }
    }
    Ok(limits)
}

/// Whether `workspace` is `task_workspace` or lies below it. A task whose
/// workspace is not an absolute path (a repository's address) contains none,
/// and a `..` is refused, since a link before it can lead elsewhere.
fn lies_inside(workspace: &str, task_workspace: &str, on_executor: bool) -> bool {
    use crate::handlers::tasks::normalize_workspace_path_buf;
    use crate::hosted_workspace::validate_executor_workspace_path;
    let components = |path: &str| -> Vec<String> {
        path.split(['/', '\\'])
            .filter(|component| !component.is_empty() && *component != ".")
            .map(str::to_string)
            .collect()
    };
    if components(workspace).iter().any(|component| component == "..") {
        return false;
    }
    if on_executor {
        // A path of the executor's system, which may not be this server's.
        return [workspace, task_workspace]
            .into_iter()
            .all(|path| validate_executor_workspace_path(path).is_ok())
            && components(workspace).starts_with(&components(task_workspace));
    }
    match (
        normalize_workspace_path_buf(workspace),
        normalize_workspace_path_buf(task_workspace),
    ) {
        (Ok(workspace), Ok(task_workspace)) => workspace.starts_with(task_workspace),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::lies_inside;

    /// A workspace on an executor is compared as a path of the executor's
    /// system, whichever system this server runs on.
    #[test]
    fn a_workspace_on_an_executor_is_compared_as_the_executors_path() {
        for (workspace, task, inside) in [
            (r"C:\work\repo", r"C:\work\repo", true),
            (r"C:\work\repo\crate", "C:/work/repo", true),
            (r"C:\work\repo-2", r"C:\work\repo", false),
            ("/srv/repo/crate", "/srv/repo/", true),
            ("/srv/repo-2", "/srv/repo", false),
            ("/srv/repo/../other", "/srv/repo", false),
            ("/srv/repo", "https://example.com/repo.git", false),
        ] {
            assert_eq!(
                lies_inside(workspace, task, true),
                inside,
                "{workspace} in {task}"
            );
        }
    }
}
