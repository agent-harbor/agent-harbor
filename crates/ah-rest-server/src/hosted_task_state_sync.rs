// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hosted task's `.ah/` state, kept in step between the task's executor and
//! the executor of a session placed elsewhere
//! (`specs/Hosted-Tenant-Isolation.md` §"Task state on more than one
//! executor").
//!
//! A hosted task's state (memory, loop state, graph, context files) is in its
//! workspace on the task's executor ([`crate::hosted_workspace`]). A session
//! of the task placed on another executor works in a workspace on _its_
//! executor, and its agent edits `.ah/` there. The owner decided (2026-10-16)
//! that such a session gets the task's state copied in when it starts and
//! merged back when it ends. This module does both, as the server, through the
//! hosted workspace verb only: every file moves through this process's memory,
//! one at a time, between two executors, and nothing is written to the
//! server's own disk.
//!
//! # The model
//!
//! - A **replica** is the session's workspace on its executor (the executor
//!   and the session's mount path there). Sessions of one task sharing an
//!   executor and a directory share one replica.
//! - Its **base** is the content both sides agreed on at the last reconcile,
//!   kept on the task's executor below `.ah/sync/replicas/<key>/`: the hashes
//!   in `base.json`, and the content of each text file below `base/`.
//! - A **reconcile** compares, for every synced path, the base `b`, the task's
//!   file `t` and the replica's `x` ([`decide`]): an unchanged side takes the
//!   other's version; two changes to a text file are merged three-way
//!   ([`merge3`]); anything else that changed on both sides is a **conflict**,
//!   resolved in favour of the task's version with the session's version kept
//!   beside it ([`conflict_copy_path`]) and logged on the session. Every write
//!   and removal is a compare-and-set against what the reconcile read, so a
//!   concurrent writer makes it start over instead of being overwritten.
//!
//! The first reconcile of a replica, when a session starts, is a plain copy:
//! the replica becomes the task's state. A merge-back never copies.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use ah_executor_control_proto::workspace::{
    MAX_WORKSPACE_LIST_DEPTH, MAX_WORKSPACE_LIST_ENTRIES, MAX_WORKSPACE_READ_BYTES,
    MAX_WORKSPACE_WRITE_BYTES,
};
use ah_executor_control_proto::{
    PullRpcRequest, WorkspaceEntryKind, WorkspaceExpectation, WorkspaceScope,
};
use ah_local_db::{TaskId, TaskStore, TenantContext};
use serde::{Deserialize, Serialize};

use crate::error::{ServerError, ServerResult};
use crate::hosted_workspace::HostedWorkspace;
use crate::state::AppState;

/// Where the sync keeps its own records on the task's executor. Never synced.
pub const SYNC_STATE_DIRECTORY: &str = ".ah/sync";

/// The subtrees of `.ah/` that are task state, synced to their full depth.
pub const SYNCED_SUBTREES: [&str; 3] = [".ah/memory", ".ah/graph", ".ah/loop-state"];

/// How long a session's start waits for its executors to take the copy-in.
pub const COPY_IN_DEADLINE: Duration = Duration::from_secs(15 * 60);

/// The first and the longest wait between two attempts of a merge-back.
const MERGE_BACKOFF_START: Duration = Duration::from_secs(1);
const MERGE_BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);

/// The longest wait between two attempts of a copy-in.
const COPY_IN_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How often one attempt starts over after a concurrent writer changed a file
/// it read.
const MAX_RESTARTS: usize = 5;

/// The version of `base.json` this server writes and reads.
const BASE_VERSION: u32 = 1;

/// The longest one side's line diff of a three-way merge may take. A diff
/// that runs out of time is still a correct diff, only not a minimal one (the
/// rest of the file is one change), so the merge is at worst a conflict: the
/// bound keeps two large, unrelated edits from holding a worker for as long as
/// a Myers diff of them takes (quadratic in the lines changed).
const MERGE_DIFF_BUDGET: Duration = Duration::from_secs(1);

/// Whether `path` (relative to the workspace, `/`-separated) is task state the
/// sync carries: below one of [`SYNCED_SUBTREES`], or a regular file directly
/// in `.ah/` that is not a `*.toml` (the checkout's own recipes and
/// configuration).
pub fn is_synced_path(path: &str) -> bool {
    if SYNCED_SUBTREES
        .iter()
        .any(|subtree| path.strip_prefix(subtree).is_some_and(|rest| rest.starts_with('/')))
    {
        return true;
    }
    match path.strip_prefix(".ah/") {
        Some(name) => !name.is_empty() && !name.contains('/') && !name.ends_with(".toml"),
        None => false,
    }
}

/// Whether `path` names a text file a three-way line merge may combine.
pub fn is_text_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    [".md", ".markdown", ".txt", ".org"]
        .iter()
        .any(|extension| name.ends_with(extension))
}

/// The replica key of a replica: the BLAKE3 of its executor and its path, a
/// safe path component.
pub fn replica_key(executor_id: &str, root: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(executor_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(root.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// The path, on the task's executor, of the base copy of `path`.
fn base_copy_path(key: &str, path: &str) -> String {
    let rest = path.strip_prefix(".ah/").unwrap_or(path);
    format!("{SYNC_STATE_DIRECTORY}/replicas/{key}/base/{rest}")
}

/// The path, on the task's executor, of the replica's `base.json`.
fn base_json_path(key: &str) -> String {
    format!("{SYNC_STATE_DIRECTORY}/replicas/{key}/base.json")
}

/// Where the session's version of a conflicting `path` is kept beside the
/// task's: `<stem>.sync-conflict-<session>[-<n>]<extension>`, `n` from 2 when
/// an earlier copy exists.
pub fn conflict_copy_path(path: &str, session_id: &str, attempt: usize) -> String {
    let (directory, name) = match path.rsplit_once('/') {
        Some((directory, name)) => (Some(directory), name),
        None => (None, path),
    };
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    let session: String =
        session_id.chars().filter(|ch| ch.is_ascii_alphanumeric()).take(8).collect();
    let suffix = if attempt > 1 {
        format!("-{attempt}")
    } else {
        String::new()
    };
    let file = format!("{stem}.sync-conflict-{session}{suffix}{extension}");
    match directory {
        Some(directory) => format!("{directory}/{file}"),
        None => file,
    }
}

/// What a reconcile does with one path, from the base's hash `b`, the task's
/// `t` and the replica's `x` (each `None` when absent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Both sides hold the same content.
    InStep,
    /// Only the task changed it: the replica takes the task's version.
    TaskToReplica,
    /// Only the session changed it: the task takes the replica's version.
    ReplicaToTask,
    /// Both changed it.
    BothChanged,
}

/// [`Decision`] for one path.
pub fn decide(b: Option<&str>, t: Option<&str>, x: Option<&str>) -> Decision {
    if t == x {
        Decision::InStep
    } else if x == b {
        Decision::TaskToReplica
    } else if t == b {
        Decision::ReplicaToTask
    } else {
        Decision::BothChanged
    }
}

/// A three-way line merge of `ours` and `theirs`, both changed from `base`.
///
/// Each side's changes are computed against the base as hunks (Myers). Hunks
/// of the two sides that overlap, or touch, form one region; a region changed
/// by one side takes that side's lines, one changed identically by both takes
/// them once, and one changed differently by both is a conflict (`None`).
/// Touching changes are conflicts, as in `diff3`: nothing decides their order.
pub fn merge3(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let base_lines: Vec<&str> = base.split_inclusive('\n').collect();
    let our_lines: Vec<&str> = ours.split_inclusive('\n').collect();
    let their_lines: Vec<&str> = theirs.split_inclusive('\n').collect();
    let ours = hunks(&base_lines, &our_lines);
    let theirs = hunks(&base_lines, &their_lines);
    let mut out = String::with_capacity(base.len().max(ours.len()));
    let (mut next_ours, mut next_theirs, mut position) = (0usize, 0usize, 0usize);
    loop {
        let start = match (ours.get(next_ours), theirs.get(next_theirs)) {
            (None, None) => break,
            (Some(hunk), None) | (None, Some(hunk)) => hunk.start,
            (Some(left), Some(right)) => left.start.min(right.start),
        };
        // Gather every hunk of either side that overlaps or touches the
        // region, until it stops growing.
        let (mut end, mut ours_end, mut theirs_end) = (start, next_ours, next_theirs);
        loop {
            let mut grew = false;
            while let Some(hunk) = ours.get(ours_end).filter(|hunk| hunk.start <= end) {
                end = end.max(hunk.end);
                ours_end += 1;
                grew = true;
            }
            while let Some(hunk) = theirs.get(theirs_end).filter(|hunk| hunk.start <= end) {
                end = end.max(hunk.end);
                theirs_end += 1;
                grew = true;
            }
            if !grew {
                break;
            }
        }
        let our_region = &ours[next_ours..ours_end];
        let their_region = &theirs[next_theirs..theirs_end];
        let merged = match (our_region.is_empty(), their_region.is_empty()) {
            (false, true) => apply(&base_lines, start, end, our_region),
            (true, false) => apply(&base_lines, start, end, their_region),
            _ => {
                let left = apply(&base_lines, start, end, our_region);
                let right = apply(&base_lines, start, end, their_region);
                if left != right {
                    return None;
                }
                left
            }
        };
        out.extend(base_lines[position..start].iter().copied());
        out.push_str(&merged);
        position = end;
        next_ours = ours_end;
        next_theirs = theirs_end;
    }
    out.extend(base_lines[position..].iter().copied());
    Some(out)
}

/// One side's change to the base: `base[start..end]` replaced by `lines`.
#[derive(Debug)]
struct Hunk<'a> {
    start: usize,
    end: usize,
    lines: Vec<&'a str>,
}

/// The hunks that turn `base` into `side`, in order, adjacent ones joined.
fn hunks<'a>(base: &[&'a str], side: &[&'a str]) -> Vec<Hunk<'a>> {
    use similar::DiffOp;
    let mut hunks: Vec<Hunk<'a>> = Vec::new();
    let deadline = std::time::Instant::now() + MERGE_DIFF_BUDGET;
    for op in
        similar::capture_diff_slices_deadline(similar::Algorithm::Myers, base, side, Some(deadline))
    {
        let (start, end, lines) = match op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete {
                old_index, old_len, ..
            } => (old_index, old_index + old_len, Vec::new()),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (
                old_index,
                old_index,
                side[new_index..new_index + new_len].to_vec(),
            ),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (
                old_index,
                old_index + old_len,
                side[new_index..new_index + new_len].to_vec(),
            ),
        };
        match hunks.last_mut() {
            Some(last) if last.end == start => {
                last.end = end;
                last.lines.extend(lines);
            }
            _ => hunks.push(Hunk { start, end, lines }),
        }
    }
    hunks
}

/// `base[start..end]` with `region`'s hunks applied.
fn apply(base: &[&str], start: usize, end: usize, region: &[Hunk<'_>]) -> String {
    let mut out = String::new();
    let mut cursor = start;
    for hunk in region {
        out.extend(base[cursor..hunk.start].iter().copied());
        out.extend(hunk.lines.iter().copied());
        cursor = hunk.end;
    }
    out.extend(base[cursor..end].iter().copied());
    out
}

/// What `base.json` records: every synced path's agreed BLAKE3.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BaseRecord {
    version: u32,
    executor: String,
    root: String,
    files: BTreeMap<String, String>,
}

/// The two sides of one replica's reconcile.
struct Sides {
    task: HostedWorkspace,
    replica: HostedWorkspace,
}

/// Why one reconcile attempt stopped.
enum Stop {
    /// A file changed between the read and the write: start over.
    Restart,
    /// Anything else.
    Failed(ServerError),
}

impl From<ServerError> for Stop {
    fn from(error: ServerError) -> Self {
        match error {
            ServerError::PreconditionFailed(_) => Stop::Restart,
            other => Stop::Failed(other),
        }
    }
}

/// A synced path's state on one side: its BLAKE3, or `None` for a file over
/// the transfer limit.
type Manifest = BTreeMap<String, Option<String>>;

/// One conflict a reconcile recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The synced path.
    pub path: String,
    /// What each side did, in words.
    pub what: String,
    /// Where the session's version was kept, when it had one.
    pub copy: Option<String>,
}

/// What one reconcile did.
#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// The first reconcile of the replica, which copied the task's state in.
    pub copied_in: bool,
    /// Paths the replica took from the task (written or removed).
    pub to_replica: Vec<String>,
    /// Paths the task took from the replica (written or removed).
    pub to_task: Vec<String>,
    /// Paths merged three-way and written to both.
    pub merged: Vec<String>,
    /// The replica's pre-existing paths a copy-in replaced or removed.
    pub displaced: Vec<String>,
    /// Conflicts, each kept and logged.
    pub conflicts: Vec<Conflict>,
}

impl Outcome {
    /// The lines this outcome is logged on the session with: one summary, and
    /// one `warn` line per conflict.
    pub fn log_lines(&self, what: &str) -> Vec<(bool, String)> {
        let list = |paths: &[String]| {
            if paths.is_empty() {
                "none".to_string()
            } else {
                paths.join(", ")
            }
        };
        let mut lines = vec![(
            false,
            format!(
                "{what}: {} to this session's workspace ({}), {} to the task's ({}), {} merged ({}){}",
                self.to_replica.len(),
                list(&self.to_replica),
                self.to_task.len(),
                list(&self.to_task),
                self.merged.len(),
                list(&self.merged),
                if self.displaced.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; the copy replaced or removed what this workspace held at {}",
                        list(&self.displaced)
                    )
                }
            ),
        )];
        for conflict in &self.conflicts {
            lines.push((
                true,
                format!(
                    "task state conflict at {}: {}; the task's version is kept{}",
                    conflict.path,
                    conflict.what,
                    match conflict.copy.as_deref() {
                        Some(copy) => format!(" and this session's is at {copy}"),
                        None => String::new(),
                    }
                ),
            ));
        }
        lines
    }
}

/// Whether a reconcile may start with a copy (a session's start) or only
/// merge (its end).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Copy the task's state in when the replica has no base yet.
    CopyIn,
    /// Never copy: with no base nothing is removed, a file only one side has
    /// is carried to the other, and a file both hold differently is a
    /// conflict.
    MergeBack,
}

/// A session of a hosted task placed on another executor than the task's.
#[derive(Debug, Clone)]
pub struct SyncedSession {
    task: ah_local_db::TaskRecord,
    session_id: String,
    replica_root: String,
    replica_executor: String,
    key: String,
}

impl SyncedSession {
    /// The synced session `session_id` is, or `None` when it is not synced:
    /// it belongs to no task, its task has no workspace path, it was placed on
    /// the task's own executor, or it has no workspace (`replica_root`, its
    /// `ExecuteAgent` working directory).
    pub async fn resolve(
        state: &AppState,
        tenant: &TenantContext,
        session_id: &str,
        replica_root: Option<&str>,
    ) -> ServerResult<Option<Self>> {
        let Some(replica_root) = replica_root.filter(|root| !root.trim().is_empty()) else {
            return Ok(None);
        };
        let record = ah_local_db::SessionStore::for_database(state.db.as_ref(), tenant)
            .get(session_id)
            .await
            .map_err(|err| ServerError::Internal(format!("read the session: {err}")))?;
        let Some(task_id) = record.and_then(|record| record.task_id) else {
            return Ok(None);
        };
        let Some(task) = TaskStore::for_database(state.db.as_ref(), tenant)
            .get(&TaskId(task_id.clone()))
            .await
            .map_err(|err| ServerError::Internal(format!("read the session's task: {err}")))?
        else {
            return Ok(None);
        };
        if task.workspace_path.as_deref().is_none_or(|root| root.trim().is_empty()) {
            return Ok(None);
        }
        let Some(replica_executor) =
            crate::hosted_placement::placed_executor(state, tenant, session_id).await?
        else {
            return Ok(None);
        };
        let task_executor =
            crate::hosted_workspace::task_executor_id(state, tenant, &task_id).await?;
        if task_executor.as_deref().is_none_or(|executor| executor == replica_executor) {
            return Ok(None);
        }
        Ok(Some(Self {
            key: replica_key(&replica_executor, replica_root),
            task,
            session_id: session_id.to_string(),
            replica_root: replica_root.to_string(),
            replica_executor,
        }))
    }

    /// The replica's key ([`replica_key`]).
    pub fn key(&self) -> &str {
        &self.key
    }

    async fn sides(&self, state: &AppState, tenant: &TenantContext) -> ServerResult<Sides> {
        let task = HostedWorkspace::for_task(state, tenant, &self.task).await?;
        let replica =
            HostedWorkspace::for_session(state, tenant, &self.session_id, &self.replica_root)
                .await?;
        Ok(Sides { task, replica })
    }

    /// Reconcile the replica with the task's workspace once, starting over
    /// (up to [`MAX_RESTARTS`] times) when a concurrent writer changed a file
    /// it read. One reconcile of a replica runs at a time in this process; a
    /// reconcile on another replica of the server is caught by the
    /// compare-and-sets.
    pub async fn reconcile(
        &self,
        state: &AppState,
        tenant: &TenantContext,
        mode: Mode,
    ) -> ServerResult<Outcome> {
        let lock = replica_lock(&format!(
            "{}:{}:{}",
            tenant.org_id().as_str(),
            self.task.id.0,
            self.key
        ));
        let _guard = lock.lock().await;
        let sides = self.sides(state, tenant).await?;
        for _ in 0..=MAX_RESTARTS {
            match self.reconcile_once(&sides, mode).await {
                Ok(outcome) => return Ok(outcome),
                Err(Stop::Restart) => continue,
                Err(Stop::Failed(error)) => return Err(error),
            }
        }
        Err(ServerError::PreconditionFailed(format!(
            "the task state of session {} kept changing while it was reconciled",
            self.session_id
        )))
    }

    async fn reconcile_once(&self, sides: &Sides, mode: Mode) -> Result<Outcome, Stop> {
        let base_path = base_json_path(&self.key);
        let (base, base_expect) = match sides
            .task
            .read(
                WorkspaceScope::TaskState,
                &base_path,
                MAX_WORKSPACE_READ_BYTES,
            )
            .await?
        {
            Some(file) => {
                let expect = WorkspaceExpectation::Blake3 {
                    hash: blake3::hash(&file.bytes).to_hex().to_string(),
                };
                let record: BaseRecord = serde_json::from_slice(&file.bytes).map_err(|err| {
                    Stop::Failed(ServerError::Internal(format!(
                        "the task state sync's base {base_path} cannot be read: {err}"
                    )))
                })?;
                (Some(record), expect)
            }
            None => (None, WorkspaceExpectation::Absent),
        };
        let task_files = synced_files(&sides.task).await?;
        let replica_files = synced_files(&sides.replica).await?;
        let mut outcome = Outcome::default();
        let mut agreed: BTreeMap<String, String> = BTreeMap::new();
        let mut contents: HashMap<String, Vec<u8>> = HashMap::new();

        if base.is_none() && mode == Mode::CopyIn {
            outcome.copied_in = true;
            for (path, task_hash) in &task_files {
                let Some(task_hash) = task_hash else {
                    outcome.conflicts.push(too_large(path));
                    continue;
                };
                // A replica file over the transfer limit cannot be compared or
                // replaced by compare-and-set: it is kept, and reported.
                if matches!(replica_files.get(path), Some(None)) {
                    outcome.conflicts.push(too_large(path));
                    continue;
                }
                let replica_hash = replica_files.get(path).cloned().flatten();
                if replica_hash.as_deref() != Some(task_hash.as_str()) {
                    let bytes = read_expected(&sides.task, path, task_hash).await?;
                    write_expected(&sides.replica, path, &bytes, expectation(&replica_hash))
                        .await?;
                    if replica_files.contains_key(path) {
                        outcome.displaced.push(path.clone());
                    }
                    outcome.to_replica.push(path.clone());
                    contents.insert(path.clone(), bytes);
                }
                agreed.insert(path.clone(), task_hash.clone());
            }
            for (path, replica_hash) in &replica_files {
                if task_files.contains_key(path) {
                    continue;
                }
                let Some(replica_hash) = replica_hash else {
                    outcome.conflicts.push(too_large(path));
                    continue;
                };
                sides
                    .replica
                    .remove(
                        path,
                        Some(WorkspaceExpectation::Blake3 {
                            hash: replica_hash.clone(),
                        }),
                    )
                    .await?;
                outcome.displaced.push(path.clone());
                outcome.to_replica.push(path.clone());
            }
        } else {
            let base_files = base.as_ref().map(|base| base.files.clone()).unwrap_or_default();
            let paths: BTreeSet<&String> =
                task_files.keys().chain(replica_files.keys()).chain(base_files.keys()).collect();
            for path in paths {
                let b = base_files.get(path).map(String::as_str);
                let t_entry = task_files.get(path);
                let x_entry = replica_files.get(path);
                // A file over the transfer limit on either side cannot be
                // compared or moved: both keep what they have.
                if matches!(t_entry, Some(None)) || matches!(x_entry, Some(None)) {
                    outcome.conflicts.push(too_large(path));
                    if let Some(b) = b {
                        agreed.insert(path.clone(), b.to_string());
                    }
                    continue;
                }
                let t = t_entry.cloned().flatten();
                let x = x_entry.cloned().flatten();
                match decide(b, t.as_deref(), x.as_deref()) {
                    Decision::InStep => {
                        if let Some(t) = t {
                            agreed.insert(path.clone(), t);
                        }
                    }
                    Decision::TaskToReplica => {
                        self.carry(&sides.task, &sides.replica, path, &t, &x, &mut contents)
                            .await?;
                        outcome.to_replica.push(path.clone());
                        if let Some(t) = t {
                            agreed.insert(path.clone(), t);
                        }
                    }
                    Decision::ReplicaToTask => {
                        self.carry(&sides.replica, &sides.task, path, &x, &t, &mut contents)
                            .await?;
                        outcome.to_task.push(path.clone());
                        if let Some(x) = x {
                            agreed.insert(path.clone(), x);
                        }
                    }
                    Decision::BothChanged => {
                        match self.both_changed(sides, path, b, &t, &x, &mut contents).await? {
                            Some(merged_hash) => {
                                outcome.merged.push(path.clone());
                                agreed.insert(path.clone(), merged_hash);
                            }
                            None => {
                                let conflict = self
                                    .keep_task_version(sides, path, &t, &x, &mut contents)
                                    .await?;
                                outcome.conflicts.push(conflict);
                                if let Some(t) = t {
                                    agreed.insert(path.clone(), t);
                                }
                            }
                        }
                    }
                }
            }
        }

        // The base: the content of every agreed text file whose agreement
        // changed, then `base.json`, last and compare-and-set.
        let previous = base.as_ref().map(|base| base.files.clone()).unwrap_or_default();
        for (path, hash) in &agreed {
            if !is_text_path(path) || previous.get(path) == Some(hash) {
                continue;
            }
            let bytes = match contents.get(path) {
                Some(bytes) if blake3::hash(bytes).to_hex().as_str() == hash.as_str() => {
                    bytes.clone()
                }
                _ => read_expected(&sides.task, path, hash).await?,
            };
            sides
                .task
                .write(
                    &base_copy_path(&self.key, path),
                    &bytes,
                    false,
                    None,
                    MAX_WORKSPACE_WRITE_BYTES,
                )
                .await?;
        }
        for path in previous.keys() {
            if is_text_path(path) && !agreed.contains_key(path) {
                sides.task.remove(&base_copy_path(&self.key, path), None).await?;
            }
        }
        let record = BaseRecord {
            version: BASE_VERSION,
            executor: self.replica_executor.clone(),
            root: self.replica_root.clone(),
            files: agreed,
        };
        let encoded = serde_json::to_vec_pretty(&record).map_err(|err| {
            Stop::Failed(ServerError::Internal(format!(
                "encode the task state sync's base: {err}"
            )))
        })?;
        write_expected(&sides.task, &base_path, &encoded, Some(base_expect)).await?;
        Ok(outcome)
    }

    /// Carry `path` from `from` (holding `from_hash`) to `to` (holding
    /// `to_hash`): write it, or remove it when `from` no longer has it.
    async fn carry(
        &self,
        from: &HostedWorkspace,
        to: &HostedWorkspace,
        path: &str,
        from_hash: &Option<String>,
        to_hash: &Option<String>,
        contents: &mut HashMap<String, Vec<u8>>,
    ) -> Result<(), Stop> {
        match from_hash {
            Some(hash) => {
                let bytes = read_expected(from, path, hash).await?;
                write_expected(to, path, &bytes, expectation(to_hash)).await?;
                contents.insert(path.to_string(), bytes);
            }
            None => {
                to.remove(path, expectation(to_hash)).await?;
            }
        }
        Ok(())
    }

    /// Both sides changed `path`: merge a text file three-way against its
    /// verified base, writing the result to both; `None` when it cannot be
    /// merged (a conflict).
    async fn both_changed(
        &self,
        sides: &Sides,
        path: &str,
        b: Option<&str>,
        t: &Option<String>,
        x: &Option<String>,
        contents: &mut HashMap<String, Vec<u8>>,
    ) -> Result<Option<String>, Stop> {
        let (Some(b), Some(t), Some(x)) = (b, t.as_deref(), x.as_deref()) else {
            return Ok(None);
        };
        if !is_text_path(path) {
            return Ok(None);
        }
        // The base copy is trusted only when it is what `base.json` agreed.
        let Some(base_file) = sides
            .task
            .read(
                WorkspaceScope::TaskState,
                &base_copy_path(&self.key, path),
                MAX_WORKSPACE_READ_BYTES,
            )
            .await?
        else {
            return Ok(None);
        };
        if blake3::hash(&base_file.bytes).to_hex().as_str() != b {
            return Ok(None);
        }
        let task_bytes = read_expected(&sides.task, path, t).await?;
        let replica_bytes = read_expected(&sides.replica, path, x).await?;
        let (Ok(base_text), Ok(task_text), Ok(replica_text)) = (
            String::from_utf8(base_file.bytes),
            String::from_utf8(task_bytes),
            String::from_utf8(replica_bytes),
        ) else {
            return Ok(None);
        };
        // The diffs are CPU work bounded by MERGE_DIFF_BUDGET each, kept off
        // the async workers.
        let merged =
            tokio::task::spawn_blocking(move || merge3(&base_text, &task_text, &replica_text))
                .await
                .map_err(|err| {
                    Stop::Failed(ServerError::Internal(format!(
                        "the three-way merge of {path} did not finish: {err}"
                    )))
                })?;
        let Some(merged) = merged else {
            return Ok(None);
        };
        let merged = merged.into_bytes();
        write_expected(
            &sides.task,
            path,
            &merged,
            Some(WorkspaceExpectation::Blake3 {
                hash: t.to_string(),
            }),
        )
        .await?;
        write_expected(
            &sides.replica,
            path,
            &merged,
            Some(WorkspaceExpectation::Blake3 {
                hash: x.to_string(),
            }),
        )
        .await?;
        let hash = blake3::hash(&merged).to_hex().to_string();
        contents.insert(path.to_string(), merged);
        Ok(Some(hash))
    }

    /// Resolve a conflict at `path` in favour of the task's version: keep the
    /// session's version beside it on the task's executor, and bring the
    /// replica back to the task's version.
    async fn keep_task_version(
        &self,
        sides: &Sides,
        path: &str,
        t: &Option<String>,
        x: &Option<String>,
        contents: &mut HashMap<String, Vec<u8>>,
    ) -> Result<Conflict, Stop> {
        let what = match (t.is_some(), x.is_some()) {
            (true, true) => "both this session and the task changed it",
            (true, false) => "this session removed it while the task changed it",
            (false, true) => "the task removed it while this session changed it",
            (false, false) => "both removed it",
        }
        .to_string();
        let copy = match x {
            Some(x) => {
                let bytes = read_expected(&sides.replica, path, x).await?;
                Some(self.write_conflict_copy(&sides.task, path, &bytes).await?)
            }
            None => None,
        };
        self.carry(&sides.task, &sides.replica, path, t, x, contents).await?;
        Ok(Conflict {
            path: path.to_string(),
            what,
            copy,
        })
    }

    /// Write `bytes` at the first free conflict copy of `path` on `task`.
    async fn write_conflict_copy(
        &self,
        task: &HostedWorkspace,
        path: &str,
        bytes: &[u8],
    ) -> Result<String, Stop> {
        for attempt in 1..=64 {
            let copy = conflict_copy_path(path, &self.session_id, attempt);
            match task
                .write(
                    &copy,
                    bytes,
                    false,
                    Some(WorkspaceExpectation::Absent),
                    MAX_WORKSPACE_WRITE_BYTES,
                )
                .await
            {
                Ok(_) => return Ok(copy),
                Err(ServerError::PreconditionFailed(_)) => continue,
                Err(error) => return Err(Stop::Failed(error)),
            }
        }
        Err(Stop::Failed(ServerError::Conflict(format!(
            "no free conflict copy name for {path}"
        ))))
    }
}

/// The conflict a file over the transfer limit is reported as.
fn too_large(path: &str) -> Conflict {
    Conflict {
        path: path.to_string(),
        what: format!(
            "it is over the {} MiB transfer limit, so neither side's version was carried",
            MAX_WORKSPACE_READ_BYTES / (1024 * 1024)
        ),
        copy: None,
    }
}

/// The compare-and-set a write or removal of a file holding `hash` expects.
fn expectation(hash: &Option<String>) -> Option<WorkspaceExpectation> {
    Some(match hash {
        Some(hash) => WorkspaceExpectation::Blake3 { hash: hash.clone() },
        None => WorkspaceExpectation::Absent,
    })
}

/// Read `path` from `workspace`, which must still hold content `hash`.
async fn read_expected(
    workspace: &HostedWorkspace,
    path: &str,
    hash: &str,
) -> Result<Vec<u8>, Stop> {
    match workspace
        .read(WorkspaceScope::TaskState, path, MAX_WORKSPACE_READ_BYTES)
        .await?
    {
        Some(file) if blake3::hash(&file.bytes).to_hex().as_str() == hash => Ok(file.bytes),
        _ => Err(Stop::Restart),
    }
}

/// Write `bytes` at `path` of `workspace`, compare-and-set against `expect`.
async fn write_expected(
    workspace: &HostedWorkspace,
    path: &str,
    bytes: &[u8],
    expect: Option<WorkspaceExpectation>,
) -> Result<(), Stop> {
    workspace.write(path, bytes, false, expect, MAX_WORKSPACE_WRITE_BYTES).await?;
    Ok(())
}

/// The synced files of one side, with their BLAKE3.
async fn synced_files(workspace: &HostedWorkspace) -> Result<Manifest, Stop> {
    let mut files = Manifest::new();
    let mut listings = vec![(".ah", 1)];
    listings.extend(SYNCED_SUBTREES.iter().map(|subtree| (*subtree, MAX_WORKSPACE_LIST_DEPTH)));
    for (directory, depth) in listings {
        let Some((entries, truncated)) = workspace
            .list_hashed(
                WorkspaceScope::TaskState,
                directory,
                depth,
                MAX_WORKSPACE_LIST_ENTRIES,
            )
            .await?
        else {
            continue;
        };
        if truncated {
            return Err(Stop::Failed(ServerError::PayloadTooLarge(format!(
                "{directory} holds more than {MAX_WORKSPACE_LIST_ENTRIES} entries on executor {}; \
                 the task state sync cannot compare it",
                workspace.executor_id()
            ))));
        }
        for entry in entries {
            if entry.kind == WorkspaceEntryKind::File && is_synced_path(&entry.path) {
                files.insert(entry.path, entry.blake3);
            }
        }
    }
    Ok(files)
}

/// The in-process lock of one replica.
fn replica_lock(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let locks = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut locks = locks.lock().unwrap_or_else(|poison| poison.into_inner());
    Arc::clone(
        locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// The working directory an `ExecuteAgent` names: the session's workspace.
pub fn execute_agent_cwd(request: &PullRpcRequest) -> Option<&str> {
    match request {
        PullRpcRequest::ExecuteAgent { cwd, .. } => cwd.as_deref(),
        _ => None,
    }
}

/// Whether retrying can change `error`'s answer: an executor that is not
/// connected (or not yet), a presence or database read that failed, a file
/// that kept changing.
fn retryable(error: &ServerError) -> bool {
    matches!(
        error,
        ServerError::ExecutorUnavailable { .. }
            | ServerError::ServiceUnavailable(_)
            | ServerError::PreconditionFailed(_)
            | ServerError::Database(_)
            | ServerError::Internal(_)
    )
}

/// Log `outcome` on `session_id`.
async fn log_outcome(state: &AppState, session_id: &str, what: &str, outcome: &Outcome) {
    for (warn, line) in outcome.log_lines(what) {
        let level = if warn {
            ah_rest_api_contract::SessionLogLevel::Warn
        } else {
            ah_rest_api_contract::SessionLogLevel::Info
        };
        crate::hosted_placement::append_log(state, session_id, level, line).await;
    }
}

/// Copy the task's state into the workspace of `session_id` before its agent
/// starts, when it is a synced session. Retried, with backoff, while an
/// executor is unavailable, until [`COPY_IN_DEADLINE`]; `Err` carries the
/// reason the session must fail with.
pub async fn copy_in(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    replica_root: Option<&str>,
) -> Result<(), String> {
    copy_in_until(state, tenant, session_id, replica_root, COPY_IN_DEADLINE).await
}

async fn copy_in_until(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    replica_root: Option<&str>,
    deadline: Duration,
) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    let mut wait = MERGE_BACKOFF_START;
    loop {
        let attempt = async {
            match SyncedSession::resolve(state, tenant, session_id, replica_root).await? {
                None => Ok(None),
                Some(synced) => synced.reconcile(state, tenant, Mode::CopyIn).await.map(Some),
            }
        };
        match attempt.await {
            Ok(None) => return Ok(()),
            Ok(Some(outcome)) => {
                log_outcome(
                    state,
                    session_id,
                    "task state copied in from the task's executor",
                    &outcome,
                )
                .await;
                return Ok(());
            }
            Err(error) if retryable(&error) && started.elapsed() + wait < deadline => {
                tracing::warn!(session_id, error = %error, "task state copy-in is waiting");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(COPY_IN_BACKOFF_MAX);
            }
            Err(error) => {
                return Err(format!(
                    "the task's state could not be copied into this session's workspace: {error}"
                ));
            }
        }
    }
}

/// Merge the workspace of `session_id` back into the task's state after its
/// agent ended, when it is a synced session. Never gives up: an attempt that
/// fails is retried with backoff ([`MERGE_BACKOFF_START`] doubling to
/// [`MERGE_BACKOFF_MAX`]), and logged on the session when its reason changes.
pub async fn merge_back(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    replica_root: Option<&str>,
) {
    let mut wait = MERGE_BACKOFF_START;
    let mut last_reason: Option<String> = None;
    loop {
        let attempt = async {
            match SyncedSession::resolve(state, tenant, session_id, replica_root).await? {
                None => Ok(None),
                Some(synced) => synced.reconcile(state, tenant, Mode::MergeBack).await.map(Some),
            }
        };
        match attempt.await {
            Ok(None) => return,
            Ok(Some(outcome)) => {
                log_outcome(
                    state,
                    session_id,
                    "task state merged back into the task's executor",
                    &outcome,
                )
                .await;
                return;
            }
            Err(error) => {
                let reason = error.to_string();
                tracing::warn!(session_id, error = %reason, "task state merge-back is waiting");
                if last_reason.as_deref() != Some(reason.as_str()) {
                    crate::hosted_placement::append_log(
                        state,
                        session_id,
                        ah_rest_api_contract::SessionLogLevel::Warn,
                        format!("the task state merge is pending and will be retried: {reason}"),
                    )
                    .await;
                    last_reason = Some(reason);
                }
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(MERGE_BACKOFF_MAX);
            }
        }
    }
}

/// Whether a session in `status` has not started its agent yet: only then is
/// the task's state copied in.
pub fn not_started(status: &str) -> bool {
    matches!(status, "queued" | "pending" | "created")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_synced_paths_are_the_task_state_only() {
        for synced in [
            ".ah/memory/decisions.md",
            ".ah/memory/episodes/2026-10-20-x.md",
            ".ah/graph/graph.json",
            ".ah/loop-state/loop-state.json",
            ".ah/loop-state/dump-1/task-config.json",
            ".ah/backlog.md",
            ".ah/notes",
        ] {
            assert!(is_synced_path(synced), "{synced} is task state");
        }
        for not_synced in [
            ".ah/sync/replicas/k/base.json",
            ".ah/stash/x",
            ".ah/backstore/blob",
            ".ah/vm-recipe.toml",
            ".ah/memory-notes/a.md",
            ".ah/",
            "src/lib.rs",
            ".ahx/memory/a.md",
        ] {
            assert!(!is_synced_path(not_synced), "{not_synced} is not synced");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_decision_follows_which_side_changed() {
        assert_eq!(decide(Some("b"), Some("b"), Some("b")), Decision::InStep);
        assert_eq!(decide(None, Some("t"), Some("t")), Decision::InStep);
        assert_eq!(decide(None, None, None), Decision::InStep);
        assert_eq!(
            decide(Some("b"), Some("t"), Some("b")),
            Decision::TaskToReplica
        );
        assert_eq!(decide(Some("b"), None, Some("b")), Decision::TaskToReplica);
        assert_eq!(decide(None, Some("t"), None), Decision::TaskToReplica);
        assert_eq!(
            decide(Some("b"), Some("b"), Some("x")),
            Decision::ReplicaToTask
        );
        assert_eq!(decide(Some("b"), Some("b"), None), Decision::ReplicaToTask);
        assert_eq!(decide(None, None, Some("x")), Decision::ReplicaToTask);
        assert_eq!(
            decide(Some("b"), Some("t"), Some("x")),
            Decision::BothChanged
        );
        assert_eq!(decide(Some("b"), None, Some("x")), Decision::BothChanged);
        assert_eq!(decide(None, Some("t"), Some("x")), Decision::BothChanged);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_three_way_merge_combines_separate_changes_and_refuses_overlapping_ones() {
        let base = "one\ntwo\nthree\nfour\nfive\n";
        assert_eq!(
            merge3(
                base,
                "ONE\ntwo\nthree\nfour\nfive\n",
                "one\ntwo\nthree\nfour\nFIVE\n"
            )
            .as_deref(),
            Some("ONE\ntwo\nthree\nfour\nFIVE\n"),
            "changes far apart merge"
        );
        assert_eq!(
            merge3(
                base,
                "one\ntwo\nthree\nfour\nfive\nsix\n",
                "zero\none\ntwo\nthree\nfour\nfive\n"
            )
            .as_deref(),
            Some("zero\none\ntwo\nthree\nfour\nfive\nsix\n"),
            "insertions at either end merge"
        );
        assert_eq!(
            merge3(
                base,
                "one\nthree\nfour\nfive\n",
                "one\ntwo\nthree\nfour\nFIVE\n"
            )
            .as_deref(),
            Some("one\nthree\nfour\nFIVE\n"),
            "a removal and a change elsewhere merge"
        );
        assert_eq!(
            merge3(
                base,
                "one\nTWO\nthree\nfour\nfive\n",
                "one\nTWO\nthree\nfour\nfive\n"
            )
            .as_deref(),
            Some("one\nTWO\nthree\nfour\nfive\n"),
            "the same change on both sides is taken once"
        );
        assert_eq!(
            merge3(
                base,
                "one\nTWO\nthree\nfour\nfive\n",
                "one\n2\nthree\nfour\nfive\n"
            ),
            None,
            "two different changes to one line conflict"
        );
        assert_eq!(
            merge3(
                base,
                "one\nTWO\nthree\nfour\nfive\n",
                "one\ntwo\nTHREE\nfour\nfive\n"
            ),
            None,
            "changes to adjacent lines conflict, as in diff3"
        );
        assert_eq!(
            merge3("", "ours\n", "theirs\n"),
            None,
            "two insertions into an empty base conflict"
        );
        assert_eq!(
            merge3("a\n", "a\n", "a\n").as_deref(),
            Some("a\n"),
            "nothing changed"
        );
        assert_eq!(
            merge3("a\nb", "A\nb", "a\nb\nc").as_deref(),
            None,
            "the last line without a newline is a line too: its change touches the first"
        );
        assert_eq!(
            merge3("a\nb\nc\nd\n", "A\nb\nc\nd\n", "a\nb\nc\nd").as_deref(),
            Some("A\nb\nc\nd"),
            "a removed final newline merges with a change far away"
        );
    }

    /// One side unchanged takes the other's version exactly, whatever its line
    /// endings or final newline; CRLF lines merge as lines; and two large,
    /// unrelated rewrites end as a conflict within the diff budget instead of
    /// a Myers diff quadratic in their size.
    #[test]
    #[serial_test::parallel(env)]
    fn a_three_way_merge_keeps_either_side_whole_and_is_bounded() {
        let base = "a\r\nb\r\nc\r\nd\r\n";
        for side in ["A\r\nb\r\nc\r\nd\r\n", "a\nb\nc\nd", "", "x", "a\r\nb\r\n"] {
            assert_eq!(
                merge3(base, side, base).as_deref(),
                Some(side),
                "ours {side:?}"
            );
            assert_eq!(
                merge3(base, base, side).as_deref(),
                Some(side),
                "theirs {side:?}"
            );
            assert_eq!(
                merge3(base, side, side).as_deref(),
                Some(side),
                "both {side:?}"
            );
        }
        assert_eq!(
            merge3(base, "A\r\nb\r\nc\r\nd\r\n", "a\r\nb\r\nc\r\nD\r\n").as_deref(),
            Some("A\r\nb\r\nc\r\nD\r\n"),
            "CRLF lines far apart merge, their endings kept"
        );

        let lines = |prefix: &str| -> String {
            (0..100_000).map(|index| format!("{prefix}{index}\n")).collect()
        };
        let (base, ours, theirs) = (lines("b"), lines("o"), lines("t"));
        let started = std::time::Instant::now();
        assert_eq!(
            merge3(&base, &ours, &theirs),
            None,
            "unrelated rewrites conflict"
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the merge took {:?}: its diffs are not bounded",
            started.elapsed()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_conflict_copy_keeps_the_extension_and_never_collides() {
        assert_eq!(
            conflict_copy_path(".ah/memory/decisions.md", "1a2b3c4d-5e6f", 1),
            ".ah/memory/decisions.sync-conflict-1a2b3c4d.md"
        );
        assert_eq!(
            conflict_copy_path(".ah/memory/decisions.md", "1a2b3c4d-5e6f", 2),
            ".ah/memory/decisions.sync-conflict-1a2b3c4d-2.md"
        );
        assert_eq!(
            conflict_copy_path(".ah/loop-state/loop-state.json", "s", 1),
            ".ah/loop-state/loop-state.sync-conflict-s.json"
        );
        assert_eq!(
            conflict_copy_path(".ah/notes", "abc", 1),
            ".ah/notes.sync-conflict-abc"
        );
        assert_eq!(
            conflict_copy_path(".ah/.hidden", "abc", 1),
            ".ah/.hidden.sync-conflict-abc"
        );
        assert!(is_synced_path(&conflict_copy_path(
            ".ah/memory/a.md",
            "s",
            1
        )));
        assert!(is_synced_path(&conflict_copy_path(".ah/notes.md", "s", 3)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_base_lives_below_the_sync_directory() {
        let key = replica_key("executor-x", "/home/agent/repo");
        assert_eq!(key.len(), 64);
        assert_ne!(key, replica_key("executor-y", "/home/agent/repo"));
        assert_ne!(key, replica_key("executor-x", "/home/agent/other"));
        assert_eq!(
            base_copy_path(&key, ".ah/memory/a.md"),
            format!(".ah/sync/replicas/{key}/base/memory/a.md")
        );
        assert!(!is_synced_path(&base_copy_path(&key, ".ah/memory/a.md")));
        assert!(!is_synced_path(&base_json_path(&key)));
        assert!(is_text_path(".ah/memory/A.MD") && !is_text_path(".ah/graph/graph.json"));
    }
}
