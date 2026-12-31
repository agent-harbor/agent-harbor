// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a sub-session works, and the launcher flags it runs with — the two
//! halves of a sub-session's launch that a loop may ask for and the server
//! decides.
//!
//! ## Why a sub-session can have a workspace of its own
//!
//! `POST /tasks/{id}/sub-sessions` used to place every sub-session in the
//! task's own workspace, so a loop that wanted reviewers in workspaces of their
//! own had two options: `POST /sessions/{id}/branch` (an AgentHarborFS snapshot
//! materialised into a COPY with its own object store — the milestone round's
//! path), or doing it itself. `ah review` did it itself — `ah branch create`,
//! a private recording daemon, its own launcher — which made it a second
//! reviewer-launching implementation that could drift from the SDK surface the
//! rest of ah-lib demonstrates
//! (`milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`, M2).
//!
//! The executor has always known how to provision an isolated workspace for a
//! session: a task created with `--working-copy worktree` gets one through
//! `ah branch create` (`executor.rs`, `provision_workspace`). This module lets a
//! sub-session ask for the same thing — a `git worktree` sharing the
//! repository's object store, a copy-on-write clone with its own, or the
//! auto-isolated mode — and reports back, on the session record, where the
//! workspace is, which branch its checkout started on, and how to release it.
//! A loop learns where its agent works from the server, never from a prompt.
//!
//! ## What it does NOT let a caller do
//!
//! - Name an arbitrary directory. `{ path }` is accepted only when it is
//!   EXACTLY the root of a linked worktree of the task's own repository, as
//!   `git worktree list` reports it (the coordinator worktree a conflict
//!   resolver works in) — not a subdirectory of one, not the main checkout,
//!   not anything else — because a task-scoped token must not be able to start
//!   an agent anywhere on the host. The executor checks it again right before
//!   launch ([`revalidate_requested_path`]).
//! - Reuse another task's workspace. `{ sameAs }` names a sub-session of the
//!   SAME task, whose workspace is ready; a session of another task is refused
//!   with the same answer as one that does not exist.
//! - Write the server-owned labels. A request carrying any `ah.workspace.*` or
//!   `ah.launch.*` label is refused, on every route that creates a session
//!   ([`refuse_server_owned_launch_labels`]); a branch drops its parent's
//!   `ah.workspace.*` ([`inherited_by_branch`]).
//! - Choose launcher flags. The flags and supervisor environment a session of
//!   a task with a launch envelope runs with are derived at launch time from
//!   the envelope stored on the task row ([`launch_plan`]); a session record
//!   carries only the name of its slot.

use crate::git_invocation::QUESTION_LIMIT;
use ah_proc_contain::bounded_output::output_within;
use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_rest_api_contract::SubSessionLaunchEnvelope;
use serde::{Deserialize, Serialize};

/// Prefix of every label this module owns.
pub const WORKSPACE_LABEL_PREFIX: &str = "ah.workspace.";
/// `provisioning`, `ready` or `failed`.
pub const WORKSPACE_STATE_LABEL: &str = "ah.workspace.state";
/// Why provisioning failed.
pub const WORKSPACE_ERROR_LABEL: &str = "ah.workspace.error";
/// The provisioned workspace's path.
pub const WORKSPACE_PATH_LABEL: &str = "ah.workspace.path";
/// The working-copy mode it was provisioned with.
pub const WORKSPACE_WORKING_COPY_LABEL: &str = "ah.workspace.workingCopy";
/// The snapshot provider that provisioned it.
pub const WORKSPACE_PROVIDER_LABEL: &str = "ah.workspace.provider";
/// The branch its checkout started on.
pub const WORKSPACE_TASK_BRANCH_LABEL: &str = "ah.workspace.taskBranch";
/// The commit its checkout started at.
pub const WORKSPACE_BASE_COMMIT_LABEL: &str = "ah.workspace.baseCommit";
/// The provider's cleanup token, which `ah review cleanup` releases it with.
pub const WORKSPACE_CLEANUP_TOKEN_LABEL: &str = "ah.workspace.cleanupToken";
/// The branch the request asked the checkout to start on (`--task-id`).
pub const WORKSPACE_REQUESTED_BRANCH_LABEL: &str = "ah.workspace.requestedBranch";

/// The path a `{ path }` request named, canonicalized. The executor checks it
/// again right before it launches the session (the directory may have changed
/// since the spawn was accepted).
pub const WORKSPACE_REQUESTED_PATH_LABEL: &str = "ah.workspace.requestedPath";

/// Prefix of the launch labels this module owns.
pub const LAUNCH_LABEL_PREFIX: &str = "ah.launch.";
/// The slot of the task's launch envelope a session takes (`launchSlot`).
///
/// The only envelope state a session record carries. The launcher flags and
/// the supervisor environment are not stored on the session at all: the
/// executor derives them, every time it launches a session, from the envelope
/// stored on the TASK row (`tasks.sub_session_launch`) — so nothing a label
/// map can hold turns into a command-line flag, and a slot can only select an
/// assignment the task's creator declared. (The one other `ah.launch.*`
/// label, a session branch's `ah.launch.resume`, names the native session the
/// branch seeded; the executor derives the resume arguments from it and checks
/// it against the session's own workspace, `crate::branch_resume`.)
pub const LAUNCH_SLOT_LABEL: &str = "ah.launch.slot";

/// Whether `key` is a label only the server may write.
#[must_use]
pub fn is_server_owned_launch_label(key: &str) -> bool {
    key.starts_with(WORKSPACE_LABEL_PREFIX) || key.starts_with(LAUNCH_LABEL_PREFIX)
}

/// Refuse a caller-supplied label map that names a label only the server may
/// write.
///
/// THE intake check: every route that turns a request's labels into a
/// session's labels — `POST /api/v1/tasks`, `POST /api/v1/sessions`,
/// `POST /tasks/{id}/sub-sessions` — calls it before anything is created, and
/// the session store refuses such a request again as a backstop. An
/// `ah.workspace.*` label steers the executor (which branch `ah branch create`
/// starts from, whether a provisioned workspace is released on stop) and an
/// `ah.launch.*` label selects launcher flags; a caller that could write them
/// would bypass both the launch-envelope validation and the multi-tenant
/// refusal of operator launch decisions.
pub fn refuse_server_owned_launch_labels(labels: &HashMap<String, String>) -> Result<(), String> {
    let mut named: Vec<&str> = labels
        .keys()
        .map(String::as_str)
        .filter(|key| is_server_owned_launch_label(key))
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    named.sort_unstable();
    Err(format!(
        "labels [{}] are written only by the server: `{WORKSPACE_LABEL_PREFIX}*` records a \
         workspace the daemon provisioned and `{LAUNCH_LABEL_PREFIX}*` the launch the task's \
         envelope declared. Ask for a workspace with `workspace` and a launch slot with \
         `launchSlot` on a sub-session spawn instead",
        named.join(", ")
    ))
}

/// The labels a branched session inherits from its parent.
///
/// `ah.workspace.*` is DROPPED: it describes the parent's workspace — its path,
/// the cleanup token that releases it, its provisioning state — and a branch
/// works in a copy of its own. A child carrying it would advertise the
/// parent's tree as its own, hand out the parent's cleanup token (so releasing
/// the child releases the parent's tree), and keep the executor from
/// registering the child's own workspace for cleanup.
///
/// `ah.launch.slot` is KEPT: it is the server-validated per-sub-session
/// assignment (the account) the parent was launched under, and a branch
/// continues the parent's conversation — its native session files are seeded
/// from the parent's — so it runs under the same assignment. It selects only
/// among the slots the task's creator declared, and the task-wide part of the
/// envelope applies to every session of the task whether or not it is kept.
///
/// `ah.manager.role` is DROPPED: it names a session the Manager's launch
/// created. A branch carrying it would be ended, and its task with it, as a
/// Manager session a previous run left behind when the server starts
/// (`crate::manager_fresh_spawn::FreshSpawnHost::leftover_sessions`), and the
/// sessions its agent starts would be recorded as started by the Manager.
#[must_use]
pub fn inherited_by_branch(labels: &HashMap<String, String>) -> HashMap<String, String> {
    labels
        .iter()
        .filter(|(key, _)| !key.starts_with(WORKSPACE_LABEL_PREFIX))
        .filter(|(key, _)| key.as_str() != crate::manager_session::MANAGER_ROLE_LABEL)
        .filter(|(key, _)| {
            !key.starts_with(LAUNCH_LABEL_PREFIX) || key.as_str() == LAUNCH_SLOT_LABEL
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// `SpawnSessionRequest.workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum SubSessionWorkspaceRequest {
    /// A workspace of the session's own, provisioned when it starts.
    Provision(ProvisionRequest),
    /// The workspace another sub-session of the same task was provisioned.
    SameAs(SameAsRequest),
    /// A git worktree of the task's own repository.
    Path(PathRequest),
}

/// `{ workingCopy, fsSnapshots?, branch? }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProvisionRequest {
    pub working_copy: String,
    #[serde(default)]
    pub fs_snapshots: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

/// `{ sameAs }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SameAsRequest {
    pub same_as: String,
}

/// `{ path }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathRequest {
    pub path: String,
}

/// What a resolved workspace request puts on the new session.
///
/// Serializable because a hosted executor resolves a sub-session's
/// `workspace: { path }` against the task's workspace on its own disk and
/// returns this ([`ah_executor_control_proto::WorkspaceInspection::LinkedWorktree`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedWorkspace {
    /// `WorkspaceInfo::snapshot_provider` — the executor's provisioning mode.
    pub snapshot_provider: String,
    /// `WorkspaceInfo::snapshot_preference`.
    pub snapshot_preference: Vec<String>,
    /// `WorkspaceInfo::mount_path` before provisioning.
    pub mount_path: String,
    /// Server-owned labels to write.
    pub labels: HashMap<String, String>,
}

/// The executor's name for a CLI working-copy mode, or a refusal.
fn provisioning_mode(working_copy: &str) -> Result<&'static str, String> {
    match working_copy.trim().to_ascii_lowercase().as_str() {
        "worktree" | "git-worktree" | "git_worktree" => Ok("git_worktree"),
        "cow-overlay" | "cow_overlay" => Ok("cow_overlay"),
        "isolated" | "auto" => Ok("snapshot"),
        other => Err(format!(
            "workspace.workingCopy must be one of worktree, cow-overlay or isolated, not {other:?}; \
             a sub-session that should share the task's workspace names no workspace"
        )),
    }
}

/// A branch name `ah branch create --task-id` will accept, or a refusal.
fn validate_branch(branch: &str) -> Result<(), String> {
    let ok = !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with('-')
        && !branch.contains("..")
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "workspace.branch must be a plain branch name (letters, digits, `-`, `_`, `.`, `/`), \
             not {branch:?}"
        ))
    }
}

/// Resolve a `{ workingCopy }` request.
pub fn resolve_provision(
    request: &ProvisionRequest,
    task_workspace: &str,
) -> Result<ResolvedWorkspace, String> {
    let mode = provisioning_mode(&request.working_copy)?;
    let mut labels = HashMap::new();
    labels.insert(
        WORKSPACE_STATE_LABEL.to_string(),
        "provisioning".to_string(),
    );
    if let Some(branch) = request.branch.as_deref() {
        validate_branch(branch)?;
        labels.insert(
            WORKSPACE_REQUESTED_BRANCH_LABEL.to_string(),
            branch.to_string(),
        );
    }
    let fs = request.fs_snapshots.as_deref().map(str::trim).filter(|fs| !fs.is_empty());
    if let Some(fs) = fs {
        if fs.starts_with('-') || !fs.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!(
                "workspace.fsSnapshots must be a provider name, not {fs:?}"
            ));
        }
    }
    // A cow-overlay with no named provider lets `ah branch create` choose, as
    // `--fs-snapshots auto` always has; the executor's own default for the mode
    // is AgentHarborFS, which a review of a ZFS-backed repository did not get.
    let preference = match (mode, fs) {
        (_, Some(fs)) => vec![fs.to_string()],
        ("cow_overlay", None) => vec!["auto".to_string()],
        _ => Vec::new(),
    };
    Ok(ResolvedWorkspace {
        snapshot_provider: mode.to_string(),
        snapshot_preference: preference,
        mount_path: task_workspace.to_string(),
        labels,
    })
}

/// Resolve a `{ sameAs }` request from the named session's record.
///
/// `same_task` is whether that session belongs to the requesting task;
/// `mount_path` and `labels` are its workspace and labels.
pub fn resolve_same_as(
    request: &SameAsRequest,
    same_task: bool,
    mount_path: &str,
    labels: &HashMap<String, String>,
) -> Result<ResolvedWorkspace, String> {
    if !same_task {
        return Err(format!(
            "workspace.sameAs names {:?}, which is not a sub-session of this task",
            request.same_as
        ));
    }
    if labels.get(WORKSPACE_STATE_LABEL).map(String::as_str) != Some("ready") {
        return Err(format!(
            "workspace.sameAs names {:?}, whose workspace is not ready",
            request.same_as
        ));
    }
    let mut copied: HashMap<String, String> = labels
        .iter()
        .filter(|(key, _)| key.starts_with(WORKSPACE_LABEL_PREFIX))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    // The continuation works in its predecessor's tree but does not own it:
    // releasing it is the predecessor's provisioning record's job, so the token
    // is not copied and stopping the continuation releases nothing.
    copied.remove(WORKSPACE_CLEANUP_TOKEN_LABEL);
    // Nor is how the predecessor's tree was ASKED for: the continuation is
    // provisioned in place, and a requested branch would mean nothing to it.
    copied.remove(WORKSPACE_REQUESTED_BRANCH_LABEL);
    copied.remove(WORKSPACE_ERROR_LABEL);
    copied.insert(
        format!("{WORKSPACE_LABEL_PREFIX}sameAs"),
        request.same_as.clone(),
    );
    Ok(ResolvedWorkspace {
        snapshot_provider: "in_place".to_string(),
        snapshot_preference: Vec::new(),
        mount_path: mount_path.to_string(),
        labels: copied,
    })
}

/// The worktrees of the repository `dir` belongs to, as
/// `git worktree list --porcelain` reports them, canonicalized: the main
/// worktree first (`None` for a bare repository), then every linked worktree
/// that still exists on disk.
fn worktree_roots(
    git_invocation: &crate::git_invocation::GitInvocation,
    dir: &Path,
) -> Option<(Option<PathBuf>, Vec<PathBuf>)> {
    let question = git_invocation.std_command(dir, &["worktree", "list", "--porcelain", "-z"]);
    let output = match output_within(question, QUESTION_LIMIT) {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(repo = %dir.display(), %error, "cannot list a repository's worktrees");
            return None;
        }
    };
    if !output.status.success() {
        return None;
    }
    let mut main: Option<Option<PathBuf>> = None;
    let mut linked = Vec::new();
    let text = String::from_utf8_lossy(&output.stdout);
    // `-z`: attributes are NUL-terminated and an empty attribute ends a
    // record, so a path with a newline in it cannot split one record into two.
    let mut current: Option<PathBuf> = None;
    let mut bare = false;
    let mut finish = |current: &mut Option<PathBuf>, bare: &mut bool| {
        if let Some(path) = current.take() {
            let canonical = std::fs::canonicalize(&path).ok();
            if main.is_none() {
                main = Some(if *bare { None } else { canonical });
            } else if let Some(canonical) = canonical {
                linked.push(canonical);
            }
        }
        *bare = false;
    };
    for attribute in text.split('\0') {
        if attribute.is_empty() {
            finish(&mut current, &mut bare);
        } else if let Some(path) = attribute.strip_prefix("worktree ") {
            finish(&mut current, &mut bare);
            current = Some(PathBuf::from(path));
        } else if attribute == "bare" {
            bare = true;
        }
    }
    finish(&mut current, &mut bare);
    Some((main.flatten(), linked))
}

/// Resolve a `{ path }` request: accepted only for a directory that is exactly
/// the root of a LINKED worktree of the task's own repository.
///
/// The main checkout is refused: it is the operator's own working tree (or the
/// task's), and a sub-session that should work there names no workspace at
/// all. A subdirectory of a worktree is refused too, so the accepted set is
/// precisely the list `git worktree list` prints — nothing that merely shares
/// the repository's object store.
pub fn resolve_path(
    request: &PathRequest,
    task_workspace: &str,
) -> Result<ResolvedWorkspace, String> {
    resolve_path_with(
        &crate::git_invocation::GitInvocation::plain(),
        request,
        task_workspace,
    )
}

/// [`resolve_path`] with `git` invoked as `git_invocation` says: the hardened
/// invocation a hosted executor uses in a tenant's repository.
pub fn resolve_path_with(
    git_invocation: &crate::git_invocation::GitInvocation,
    request: &PathRequest,
    task_workspace: &str,
) -> Result<ResolvedWorkspace, String> {
    let requested = PathBuf::from(&request.path);
    if !requested.is_absolute() || request.path.chars().any(char::is_control) {
        return Err(format!(
            "workspace.path must be an absolute path, not {:?}",
            request.path
        ));
    }
    let canonical = std::fs::canonicalize(&requested).map_err(|error| {
        format!(
            "workspace.path {:?} is not a directory: {error}",
            request.path
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!(
            "workspace.path {:?} is not a directory",
            request.path
        ));
    }
    let (_main, linked) =
        worktree_roots(git_invocation, Path::new(task_workspace)).ok_or_else(|| {
            format!(
                "the task's workspace {task_workspace:?} is not a git checkout, so no path is a \
             worktree of it"
            )
        })?;
    if !linked.contains(&canonical) {
        return Err(format!(
            "workspace.path {:?} is not a linked git worktree of the task's repository; a \
             sub-session may start only in the task's own workspace, one the daemon provisions, \
             or the root of a worktree `git worktree add` created from the task's repository",
            request.path
        ));
    }
    let canonical = canonical.to_string_lossy().into_owned();
    let mut labels = HashMap::new();
    labels.insert(WORKSPACE_STATE_LABEL.to_string(), "ready".to_string());
    labels.insert(WORKSPACE_PATH_LABEL.to_string(), canonical.clone());
    labels.insert(
        WORKSPACE_REQUESTED_PATH_LABEL.to_string(),
        canonical.clone(),
    );
    labels.insert(
        WORKSPACE_WORKING_COPY_LABEL.to_string(),
        "in-place".to_string(),
    );
    labels.insert(WORKSPACE_PROVIDER_LABEL.to_string(), "none".to_string());
    Ok(ResolvedWorkspace {
        snapshot_provider: "in_place".to_string(),
        snapshot_preference: Vec::new(),
        mount_path: canonical,
        labels,
    })
}

/// The labels recording a workspace the executor provisioned for a session
/// that asked for one.
#[must_use]
pub fn provisioned_labels(
    output: &ah_domain_types::WorkspacePrepareOutput,
) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    labels.insert(WORKSPACE_STATE_LABEL.to_string(), "ready".to_string());
    labels.insert(
        WORKSPACE_PATH_LABEL.to_string(),
        output.exec_path.to_string_lossy().into_owned(),
    );
    labels.insert(
        WORKSPACE_WORKING_COPY_LABEL.to_string(),
        output.working_copy.clone(),
    );
    labels.insert(
        WORKSPACE_PROVIDER_LABEL.to_string(),
        output.provider.clone(),
    );
    if let Some(branch) = output.task_branch.as_deref().filter(|branch| !branch.is_empty()) {
        labels.insert(WORKSPACE_TASK_BRANCH_LABEL.to_string(), branch.to_string());
    }
    if let Some(token) = output.cleanup_token.as_deref().filter(|token| !token.is_empty()) {
        labels.insert(WORKSPACE_CLEANUP_TOKEN_LABEL.to_string(), token.to_string());
    }
    if let Some(head) = read_head(&output.exec_path) {
        labels.insert(WORKSPACE_BASE_COMMIT_LABEL.to_string(), head);
    }
    labels
}

fn read_head(dir: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!head.is_empty()).then_some(head)
}

/// The labels recording a provisioning that failed.
#[must_use]
pub fn failed_labels(error: &str) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    labels.insert(WORKSPACE_STATE_LABEL.to_string(), "failed".to_string());
    labels.insert(WORKSPACE_ERROR_LABEL.to_string(), error.to_string());
    labels
}

/// What the executor adds to a session's launch because its task declared a
/// launch envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubSessionLaunchPlan {
    /// Launcher flags, exactly [`SubSessionLaunchEnvelope::launcher_args`].
    pub args: Vec<String>,
    /// The supervisor channel, exactly `SubSessionSupervisor::launcher_env`.
    pub env: Vec<(String, String)>,
    /// Whether the launched agent's binary runs on this host, exactly
    /// [`SubSessionLaunchEnvelope::runs_agent_on_launching_host`]. When it does
    /// not (a container or VM sandbox, a cloud variant), nothing this host
    /// resolves or probes describes the binary that runs.
    pub agent_runs_on_this_host: bool,
}

/// The launch a session of a task gets from the task's envelope.
///
/// `envelope` is the envelope stored on the session's TASK row; `labels` are
/// the session's own, of which only [`LAUNCH_SLOT_LABEL`] is read. The envelope
/// is validated again here — it is read back from storage — so a plan is only
/// ever rendered from values the create-task validation would accept.
///
/// Fail-closed in both directions that matter:
/// - a task WITH an envelope launches every one of its sessions under it,
///   whether the session names a slot or not (no slot: the envelope's own
///   account and every task-wide flag);
/// - a session that names a slot its task's envelope does not declare — or a
///   slot at all when the task has no envelope (it was lost) — is refused
///   rather than launched with the launcher defaults.
pub fn launch_plan(
    envelope: Option<&SubSessionLaunchEnvelope>,
    labels: &HashMap<String, String>,
) -> Result<Option<SubSessionLaunchPlan>, String> {
    let slot = labels.get(LAUNCH_SLOT_LABEL).map(String::as_str);
    let Some(envelope) = envelope else {
        return match slot {
            None => Ok(None),
            Some(slot) => Err(format!(
                "the session names launch slot {slot:?}, but its task has no launch envelope; \
                 refusing to launch it with the launcher defaults"
            )),
        };
    };
    envelope
        .validate()
        .map_err(|error| format!("the task's stored launch envelope: {error}"))?;
    let args = envelope.launcher_args(slot.filter(|slot| !slot.is_empty()))?;
    let env = envelope
        .supervisor
        .as_ref()
        .map(ah_rest_api_contract::SubSessionSupervisor::launcher_env)
        .unwrap_or_default();
    Ok(Some(SubSessionLaunchPlan {
        args,
        env,
        agent_runs_on_this_host: envelope.runs_agent_on_launching_host(),
    }))
}

/// Read a task's stored launch envelope.
///
/// A stored envelope that no longer parses is an ERROR, never "no envelope":
/// treating it as absent would launch the task's sub-sessions with the
/// launcher defaults, which is exactly the downgrade the stored copy exists to
/// prevent.
pub async fn stored_launch_envelope(
    db: &ah_local_db::Database,
    tenant: &ah_local_db::TenantContext,
    task_id: &str,
) -> Result<Option<SubSessionLaunchEnvelope>, String> {
    let stored = ah_local_db::TaskStore::for_database(db, tenant)
        .sub_session_launch(&ah_local_db::TaskId(task_id.to_string()))
        .await
        .map_err(|error| format!("read task {task_id}'s launch envelope: {error}"))?;
    stored
        .map(|value| {
            serde_json::from_value::<SubSessionLaunchEnvelope>(value).map_err(|error| {
                format!("task {task_id}'s stored launch envelope is unreadable: {error}")
            })
        })
        .transpose()
}

/// The branch a provisioned workspace's checkout starts on, re-validated as it
/// is read: it becomes an argument of `ah branch create`.
pub fn requested_branch_from_labels(
    labels: &HashMap<String, String>,
) -> Result<Option<&str>, String> {
    match labels.get(WORKSPACE_REQUESTED_BRANCH_LABEL) {
        None => Ok(None),
        Some(branch) => validate_branch(branch).map(|()| Some(branch.as_str())),
    }
}

/// Check, right before launch, that a session whose `{ path }` was accepted at
/// spawn still starts in that worktree: `mount_path` is still the path the
/// spawn recorded, and that path still resolves to a linked worktree root of
/// the task's repository.
pub fn revalidate_requested_path(
    labels: &HashMap<String, String>,
    mount_path: &str,
    task_workspace: Option<&str>,
) -> Result<(), String> {
    let Some(requested) = labels.get(WORKSPACE_REQUESTED_PATH_LABEL) else {
        return Ok(());
    };
    let task_workspace = task_workspace.ok_or_else(|| {
        "the session was spawned into a worktree of its task's repository, but the task has no \
         workspace to check it against"
            .to_string()
    })?;
    let resolved = resolve_path(
        &PathRequest {
            path: requested.clone(),
        },
        task_workspace,
    )?;
    if resolved.mount_path != *requested || Path::new(mount_path) != Path::new(requested) {
        return Err(format!(
            "workspace.path {requested:?} no longer resolves to the worktree the spawn accepted"
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_provisioned_workspace_names_the_mode_the_executor_knows() {
        let worktree = resolve_provision(
            &ProvisionRequest {
                working_copy: "worktree".into(),
                fs_snapshots: None,
                branch: Some("ah-review-security-1".into()),
            },
            "/repo",
        )
        .expect("a worktree request resolves");
        assert_eq!(worktree.snapshot_provider, "git_worktree");
        assert_eq!(worktree.mount_path, "/repo");
        assert_eq!(
            worktree.labels.get(WORKSPACE_REQUESTED_BRANCH_LABEL).map(String::as_str),
            Some("ah-review-security-1")
        );
        let cow = resolve_provision(
            &ProvisionRequest {
                working_copy: "cow-overlay".into(),
                fs_snapshots: None,
                branch: None,
            },
            "/repo",
        )
        .expect("a cow-overlay request resolves");
        assert_eq!(cow.snapshot_provider, "cow_overlay");
        assert_eq!(cow.snapshot_preference, vec!["auto".to_string()]);
        let zfs = resolve_provision(
            &ProvisionRequest {
                working_copy: "cow-overlay".into(),
                fs_snapshots: Some("zfs".into()),
                branch: None,
            },
            "/repo",
        )
        .expect("a named provider resolves");
        assert_eq!(zfs.snapshot_preference, vec!["zfs".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_request_that_could_smuggle_a_flag_is_refused() {
        for (working_copy, fs, branch) in [
            ("in-place", None, None),
            ("worktree", Some("--evil"), None),
            ("worktree", None, Some("--upload-pack=x")),
            ("worktree", None, Some("a..b")),
            ("worktree", None, Some("a b")),
        ] {
            assert!(
                resolve_provision(
                    &ProvisionRequest {
                        working_copy: working_copy.into(),
                        fs_snapshots: fs.map(str::to_string),
                        branch: branch.map(str::to_string),
                    },
                    "/repo",
                )
                .is_err(),
                "{working_copy} {fs:?} {branch:?} must be refused"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_continuation_shares_its_predecessors_tree_but_not_its_release() {
        let mut labels = HashMap::new();
        labels.insert(WORKSPACE_STATE_LABEL.to_string(), "ready".to_string());
        labels.insert(WORKSPACE_PATH_LABEL.to_string(), "/ws".to_string());
        labels.insert(WORKSPACE_CLEANUP_TOKEN_LABEL.to_string(), "tok".to_string());
        labels.insert("sdk.role".to_string(), "reviewer".to_string());
        let request = SameAsRequest {
            same_as: "s-1".into(),
        };
        let resolved = resolve_same_as(&request, true, "/ws", &labels).expect("same task resolves");
        assert_eq!(resolved.snapshot_provider, "in_place");
        assert_eq!(resolved.mount_path, "/ws");
        assert!(!resolved.labels.contains_key(WORKSPACE_CLEANUP_TOKEN_LABEL));
        assert!(!resolved.labels.contains_key("sdk.role"));
        assert!(resolve_same_as(&request, false, "/ws", &labels).is_err());
        labels.insert(
            WORKSPACE_STATE_LABEL.to_string(),
            "provisioning".to_string(),
        );
        assert!(resolve_same_as(&request, true, "/ws", &labels).is_err());
    }

    /// A per-test log file under the temp dir; its path is printed only when
    /// the test fails, so a passing run stays quiet.
    pub(crate) struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-server-{name}-{}.log",
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create the test log");
            Self { path, file }
        }

        pub(crate) fn record(&mut self, line: impl AsRef<str>) {
            use std::io::Write as _;
            let _ = writeln!(self.file, "{}", line.as_ref());
        }
    }

    impl Drop for TestLog {
        // Reaches the captured test stderr while the failing test unwinds.
        #[allow(clippy::disallowed_methods)]
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("test log: {}", self.path.display());
            }
        }
    }

    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .reliable_output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A repository with one commit at `<root>/repo`.
    pub(crate) fn seeded_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "seed",
            ],
        );
        repo
    }

    /// `{ path }` is exactly the root of a LINKED worktree of the task's
    /// repository: not a subdirectory of one, not the main checkout, not
    /// another repository, and the executor's launch-time check refuses a
    /// worktree that has gone away since the spawn was accepted.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_worktree_of_the_tasks_repository_is_an_acceptable_path() {
        let mut log = TestLog::new("sub-session-workspace-path");
        let root = tempfile::tempdir().expect("tempdir");
        let repo = seeded_repo(root.path());
        let other = root.path().join("other");
        std::fs::create_dir_all(&other).expect("other dir");
        let worktree = root.path().join("wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "coord",
                worktree.to_str().expect("utf8"),
            ],
        );
        let nested = worktree.join("nested");
        std::fs::create_dir_all(&nested).expect("nested dir");
        git(&other, &["init", "-q"]);
        let task = repo.to_string_lossy().into_owned();
        let accepted = resolve_path(
            &PathRequest {
                path: worktree.to_string_lossy().into_owned(),
            },
            &task,
        )
        .expect("a worktree of the task's repository is accepted");
        log.record(format!("accepted {accepted:?}"));
        assert_eq!(
            accepted.mount_path,
            std::fs::canonicalize(&worktree).expect("canonical").to_string_lossy()
        );
        // The same worktree named from inside another of its worktrees.
        assert!(
            resolve_path(
                &PathRequest {
                    path: worktree.to_string_lossy().into_owned(),
                },
                &worktree.to_string_lossy(),
            )
            .is_ok()
        );
        for refused in [
            other.clone(),
            root.path().to_path_buf(),
            repo.clone(),
            nested.clone(),
            repo.join(".git"),
        ] {
            let outcome = resolve_path(
                &PathRequest {
                    path: refused.to_string_lossy().into_owned(),
                },
                &task,
            );
            log.record(format!("{} -> {outcome:?}", refused.display()));
            assert!(outcome.is_err(), "{} must be refused", refused.display());
        }
        assert!(
            resolve_path(
                &PathRequest {
                    path: "relative".into()
                },
                &task
            )
            .is_err()
        );

        // Launch-time re-validation: fine while the worktree is there…
        let labels = accepted.labels.clone();
        assert_eq!(
            revalidate_requested_path(&labels, &accepted.mount_path, Some(&task)),
            Ok(())
        );
        assert!(
            revalidate_requested_path(&labels, "/elsewhere", Some(&task)).is_err(),
            "a mount path that drifted from the accepted worktree is refused"
        );
        // …and refused once it is gone, even if a plain directory took its place.
        git(
            &repo,
            &[
                "worktree",
                "remove",
                "--force",
                worktree.to_str().expect("utf8"),
            ],
        );
        std::fs::create_dir_all(&worktree).expect("recreate as a plain dir");
        let outcome = revalidate_requested_path(&labels, &accepted.mount_path, Some(&task));
        log.record(format!("after removal -> {outcome:?}"));
        assert!(outcome.is_err());
    }

    /// The intake refusal names every server-owned label a caller tried to
    /// write and lets everything else through — including the caller-facing
    /// `ah.` labels `ah exec` sets (`ah.workflow`, `ah.origin`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_caller_cannot_write_a_server_owned_launch_or_workspace_label() {
        for key in [
            LAUNCH_SLOT_LABEL,
            "ah.launch.args",
            "ah.launch.env",
            WORKSPACE_PATH_LABEL,
            WORKSPACE_CLEANUP_TOKEN_LABEL,
            WORKSPACE_REQUESTED_BRANCH_LABEL,
            WORKSPACE_STATE_LABEL,
        ] {
            let labels = HashMap::from([(key.to_string(), "x".to_string())]);
            let refusal = refuse_server_owned_launch_labels(&labels)
                .expect_err("a server-owned label is refused");
            assert!(refusal.contains(key), "{refusal}");
        }
        let fine = HashMap::from([
            ("ah.workflow".to_string(), "review".to_string()),
            ("ah.origin".to_string(), "ah-exec".to_string()),
            ("sdk.role".to_string(), "reviewer".to_string()),
        ]);
        assert_eq!(refuse_server_owned_launch_labels(&fine), Ok(()));
    }

    /// A branch works in a copy of its own: it inherits none of its parent's
    /// workspace record (above all not the cleanup token that would release
    /// the PARENT's tree) but keeps the launch slot it continues under.
    #[test]
    #[serial_test::parallel(env)]
    fn a_branch_inherits_its_parents_slot_but_never_its_workspace() {
        let parent = HashMap::from([
            (WORKSPACE_STATE_LABEL.to_string(), "ready".to_string()),
            (WORKSPACE_PATH_LABEL.to_string(), "/ws/parent".to_string()),
            (WORKSPACE_CLEANUP_TOKEN_LABEL.to_string(), "tok".to_string()),
            (LAUNCH_SLOT_LABEL.to_string(), "security".to_string()),
            (
                "ah.launch.args".to_string(),
                r#"["--no-sandbox"]"#.to_string(),
            ),
            ("review.focus".to_string(), "security".to_string()),
        ]);
        let child = inherited_by_branch(&parent);
        assert_eq!(
            child,
            HashMap::from([
                (LAUNCH_SLOT_LABEL.to_string(), "security".to_string()),
                ("review.focus".to_string(), "security".to_string()),
            ])
        );
    }

    fn envelope(value: serde_json::Value) -> SubSessionLaunchEnvelope {
        serde_json::from_value(value).expect("an envelope")
    }

    /// The launch a session gets is rendered from its TASK's envelope: every
    /// session of a task with one gets the task-wide flags (slot or not), a
    /// slot only selects among the creator's assignments, and a slot that
    /// cannot be honoured is a refusal — never the launcher defaults.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_plan_comes_from_the_tasks_envelope_and_fails_closed() {
        // A path absolute on the host running the test: the database is a path
        // on the host that launches the session, checked by that platform's
        // rule (`/…` on Unix, a drive or UNC prefix on Windows).
        let database = std::env::temp_dir().join("h").join("daemon.sqlite");
        let database = database.to_string_lossy().into_owned();
        let declared = envelope(serde_json::json!({
            "sandbox": true,
            "sandboxType": "local",
            "homeIsolation": "isolated",
            "account": "everyone",
            "slots": { "security": { "account": "work" } },
            "supervisor": { "sessionId": "ses_parent", "database": database },
        }));
        let no_slot = launch_plan(Some(&declared), &HashMap::new())
            .expect("no slot is fine")
            .expect("an envelope always yields a plan");
        assert!(no_slot.args.contains(&"__enable_sandbox".to_string()));
        assert!(no_slot.args.windows(2).any(|pair| pair == ["--home-isolation", "isolated"]));
        assert!(no_slot.args.windows(2).any(|pair| pair == ["--account", "everyone"]));
        assert_eq!(
            no_slot.env,
            vec![
                ("AH_NOTIFY_SESSION_ID".to_string(), "ses_parent".to_string()),
                (
                    "AH_SUPERVISOR_SESSION_ID".to_string(),
                    "ses_parent".to_string()
                ),
                ("AH_SUPERVISOR_DAEMON_DB_PATH".to_string(), database.clone()),
            ]
        );
        let slotted = HashMap::from([(LAUNCH_SLOT_LABEL.to_string(), "security".to_string())]);
        let plan = launch_plan(Some(&declared), &slotted).expect("declared slot").expect("plan");
        assert!(plan.args.windows(2).any(|pair| pair == ["--account", "work"]));
        assert!(plan.args.contains(&"__enable_sandbox".to_string()));
        assert!(!plan.args.iter().any(|arg| arg == "--no-sandbox"));
        assert!(
            plan.agent_runs_on_this_host,
            "the host-local sandbox runs this host's agent binary"
        );
        let in_a_vm = envelope(serde_json::json!({ "sandbox": true, "sandboxType": "vm" }));
        assert!(
            !launch_plan(Some(&in_a_vm), &HashMap::new())
                .expect("a valid envelope")
                .expect("a plan")
                .agent_runs_on_this_host,
            "a VM sandbox runs the agent inside the VM"
        );

        let undeclared = HashMap::from([(LAUNCH_SLOT_LABEL.to_string(), "other".to_string())]);
        assert!(launch_plan(Some(&declared), &undeclared).is_err());
        // The envelope is gone but the session was spawned under one.
        assert!(launch_plan(None, &slotted).is_err());
        // No envelope and no slot: nothing to add.
        assert_eq!(launch_plan(None, &HashMap::new()), Ok(None));
        // A stored envelope that no longer validates is not launched with.
        let tampered = envelope(serde_json::json!({
            "sandbox": true,
            "supervisor": { "sessionId": "s", "database": "relative.db" },
        }));
        assert!(launch_plan(Some(&tampered), &HashMap::new()).is_err());
        let flag_account = envelope(serde_json::json!({ "account": "--no-sandbox" }));
        assert!(launch_plan(Some(&flag_account), &HashMap::new()).is_err());
    }

    /// A requested branch becomes an argument of `ah branch create`, so it is
    /// re-validated when the executor reads it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_requested_branch_is_validated_when_it_is_read() {
        let ok = HashMap::from([(
            WORKSPACE_REQUESTED_BRANCH_LABEL.to_string(),
            "ah-review/security".to_string(),
        )]);
        assert_eq!(
            requested_branch_from_labels(&ok),
            Ok(Some("ah-review/security"))
        );
        let evil = HashMap::from([(
            WORKSPACE_REQUESTED_BRANCH_LABEL.to_string(),
            "--upload-pack=x".to_string(),
        )]);
        assert!(requested_branch_from_labels(&evil).is_err());
        assert_eq!(requested_branch_from_labels(&HashMap::new()), Ok(None));
    }
}
