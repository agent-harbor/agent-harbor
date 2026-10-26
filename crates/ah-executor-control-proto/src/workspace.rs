// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hosted workspace verb: the server reads and writes a hosted session's
//! workspace on the executor that holds it, and never on its own disk
//! (`specs/Hosted-Tenant-Isolation.md` §"The server's own filesystem",
//! `specs/Executor-Enrollment.md` §"Hosted workspace operations").
//!
//! A hosted session's workspace, and a hosted task's `.ah/` state, are files on
//! the organization's executor: agents inside the task's sessions edit them
//! directly (`specs/Agent-Memory.md`). Every REST route that used to read or
//! write a task's or session's workspace path on the server sends one
//! [`crate::PullRpcRequest::Workspace`] instead, through the durable command
//! queue, to the executor the session was placed on.
//!
//! # The address
//!
//! A request names the session it acts for (`session_id`, the
//! `hosted_executor_assignments` key the server routed it by) and the
//! workspace `root`: the absolute path of that workspace ON THE EXECUTOR, taken
//! by the server from its own durable record (the task's `workspace_path`, or
//! the session's workspace mount path). The root is never taken from the REST
//! request that triggered the operation.
//!
//! # Confinement (enforced again on the executor)
//!
//! Every `path` in a [`WorkspaceOp`] is RELATIVE to `root`: `/`-separated,
//! non-empty, with no absolute or drive prefix, no `.` or `..` component, no
//! backslash, NUL or other control character. The executor resolves it below
//! the root without following any symbolic link out of it, and refuses a write
//! anywhere but below `.ah/` ([`WorkspaceScope::TaskState`]). [`validate_relative_path`]
//! is the shared check; the server runs it before it sends anything, and the
//! executor runs it again before it touches anything.

use serde::{Deserialize, Serialize};

/// Which part of the workspace an operation may touch.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceScope {
    /// Only below `.ah/`: the task's state (loop state, graph, memory, context
    /// files, the editor stash). The only scope a write may name.
    TaskState,
    /// Anywhere below the root, read-only (milestone files, a session's
    /// workspace files).
    Workspace,
}

/// The directory every [`WorkspaceScope::TaskState`] path lives below.
pub const TASK_STATE_DIRECTORY: &str = ".ah";

/// The largest file a [`WorkspaceOp::Read`] returns. A base64 body of this size
/// stays well inside [`crate::MAX_MESSAGE_BYTES`].
pub const MAX_WORKSPACE_READ_BYTES: u64 = 4 * 1024 * 1024;

/// The largest body a [`WorkspaceOp::Write`] carries, or a file it may leave.
pub const MAX_WORKSPACE_WRITE_BYTES: u64 = 4 * 1024 * 1024;

/// The most entries one [`WorkspaceOp::List`] returns.
pub const MAX_WORKSPACE_LIST_ENTRIES: u32 = 10_000;

/// The deepest one [`WorkspaceOp::List`] descends.
pub const MAX_WORKSPACE_LIST_DEPTH: u32 = 16;

/// The error code of a path the executor refused to resolve: invalid, outside
/// the operation's scope, or escaping the workspace root through a link.
pub const PATH_REFUSED_CODE: &str = "path_refused";

/// The error code of a write whose [`WorkspaceExpectation`] did not hold.
pub const PRECONDITION_FAILED_CODE: &str = "precondition_failed";

/// The error code of a body or file over its size limit.
pub const TOO_LARGE_CODE: &str = "too_large";

/// What a write expects to replace, checked and applied atomically on the
/// executor (the compare-and-set behind `If-Match`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceExpectation {
    /// The file must not exist.
    Absent,
    /// The file must exist with exactly this content (lowercase hex BLAKE3).
    Blake3 { hash: String },
}

/// What an executor inspects in a workspace, by running the same code the
/// server runs on a local workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "inspection", rename_all = "snake_case")]
pub enum WorkspaceInspection {
    /// `GET /api/v1/tasks/{id}/diff`: the task workspace's `git diff` against
    /// `HEAD`, untracked files included (`TaskDiffResponse`).
    TaskDiff { task_id: String },
    /// `GET /api/v1/tasks/{id}/milestones`: the task's `*.milestones.org` files
    /// below the root, selected by the task's prompt and parsed
    /// (`MilestoneProgressResponse`).
    TaskMilestones { task_id: String, prompt: String },
    /// `POST /api/v1/sessions/{id}/resolve-path`: resolve a token against the
    /// workspace's file index. `request_json` is the serialized
    /// `ResolvePathRequest`.
    ResolvePath { request_json: String },
    /// A sub-session's `workspace: { path }`: `path` must be the root of a
    /// linked `git worktree` of the workspace's repository; answers the
    /// sub-session's resolved workspace.
    LinkedWorktree { path: String },
}

/// Why a snapshot is materialized.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "purpose", rename_all = "snake_case")]
pub enum MaterializePurpose {
    /// A read-only seek view of the snapshot, beside the workspace
    /// (`<parent of root>/.ah-session-seek/<session_id>/<snapshot>`).
    Seek,
    /// The workspace of a branch that forks the session at the snapshot
    /// (`<parent of root>/.ah-session-branches/<child_session_id>`), with an
    /// AgentHarborFS branch registered for it on the executor.
    Fork {
        child_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch_name: Option<String>,
    },
}

/// One workspace operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkspaceOp {
    /// Describe one path, without following a link at its last component.
    Stat { scope: WorkspaceScope, path: String },
    /// Read one regular file of at most `max_bytes`
    /// ([`MAX_WORKSPACE_READ_BYTES`] at most).
    Read {
        scope: WorkspaceScope,
        path: String,
        max_bytes: u64,
    },
    /// Replace (or, with `append`, extend) one file below `.ah/`, atomically:
    /// the directories are created below the root, the content is written to a
    /// temporary file beside the target and renamed over it. `expect` is
    /// checked under the same per-file lock. A result over `max_bytes` is
    /// refused ([`TOO_LARGE_CODE`]) and leaves the file as it was.
    Write {
        path: String,
        /// Base64-STANDARD-encoded content.
        bytes_b64: String,
        #[serde(default)]
        append: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<WorkspaceExpectation>,
        max_bytes: u64,
    },
    /// List the entries below one directory, `max_depth` levels deep (1 = its
    /// direct children), never descending through a link.
    List {
        scope: WorkspaceScope,
        path: String,
        max_depth: u32,
        max_entries: u32,
    },
    /// Run one [`WorkspaceInspection`].
    Inspect { inspection: WorkspaceInspection },
    /// `appendMilestoneEntry`: insert `entry` under the heading of
    /// `milestone_id` in the task's milestone file below the root (the first
    /// `*.milestones.org` that has the heading, else the first one), with the
    /// same code a local server runs. Answers `{"file": <relative path>}`.
    AppendMilestoneEntry { milestone_id: String, entry: String },
    /// Snapshot the workspace in the executor's AgentHarborFS snapshot service.
    /// Answers the snapshot's `SnapshotMetadata` as [`WorkspaceResult::Json`].
    SnapshotCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The manifest of one of this session's snapshots. `query_json` is the
    /// serialized `AgentHarborFsManifestQuery`; answers the
    /// `AgentHarborFsManifestResponse`.
    SnapshotManifest {
        snapshot_id: String,
        query_json: String,
    },
    /// One blob, only if one of this session's snapshot `snapshot_id` contains
    /// it (a content hash is not a capability,
    /// `specs/Hosted-Tenant-Isolation.md` design rule 12).
    SnapshotBlob {
        snapshot_id: String,
        algorithm: String,
        hash: String,
    },
    /// Materialize one of this session's snapshots for `purpose`. Answers
    /// `{"mountPath", "snapshot", "branch"?}` as [`WorkspaceResult::Json`].
    SnapshotMaterialize {
        snapshot_id: String,
        purpose: MaterializePurpose,
    },
    /// [`WorkspaceOp::List`], with each regular file's BLAKE3
    /// ([`WorkspaceEntry::blake3`]) for a file of at most
    /// [`MAX_WORKSPACE_READ_BYTES`]; a larger file is listed without one. What
    /// the hosted task-state sync compares the two sides of a replica by
    /// (`specs/Hosted-Tenant-Isolation.md` §"Task state on more than one
    /// executor").
    ListHashed {
        scope: WorkspaceScope,
        path: String,
        max_depth: u32,
        max_entries: u32,
    },
    /// Remove one regular file (or link) below `.ah/`, never following a link,
    /// compare-and-set against `expect` under the same per-file lock as a
    /// write. A file already absent is [`WorkspaceResult::Missing`] unless
    /// `expect` names content. Answers [`WorkspaceResult::Missing`].
    Remove {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<WorkspaceExpectation>,
    },
    /// The user turns this executor recorded for the session the request acts
    /// for, from its own recording of that session's run (never a path the
    /// request names): what a hosted branch's child is launched with, by
    /// prompt replay. Answers `{"turns": [...], "events": n}` as
    /// [`WorkspaceResult::Json`]; no recording is no turns.
    SessionConversation {},
    /// The diff between two of this session's snapshots (`snapshot_id` against
    /// `against`). Answers the `SnapshotDiffResponse`.
    SnapshotDiff {
        snapshot_id: String,
        against: String,
    },
    /// Delete one of this session's snapshots. Answers the
    /// `DeleteSnapshotResponse`.
    SnapshotDelete { snapshot_id: String },
    /// Discard the fork a [`MaterializePurpose::Fork`] made for
    /// `child_session_id` from one of this session's snapshots: the
    /// AgentHarborFS branch registered for it, then its directory, never
    /// through a link. A fork already gone is not an error. Answers
    /// `{"discarded": bool}`.
    ForkDiscard { child_session_id: String },
}

impl WorkspaceOp {
    /// Whether delivering the operation twice has the effect of delivering it
    /// once. A write, a removal, a snapshot, a materialization, a snapshot
    /// deletion and a fork discard are not: a redelivered append appends
    /// twice, and a redelivered compare-and-set fails against its own first
    /// write. The executor runs those behind its command journal
    /// (`specs/Durable-Execution-State-and-HA.md` §4).
    pub fn is_idempotent(&self) -> bool {
        !matches!(
            self,
            WorkspaceOp::Write { .. }
                | WorkspaceOp::Remove { .. }
                | WorkspaceOp::AppendMilestoneEntry { .. }
                | WorkspaceOp::SnapshotCreate { .. }
                | WorkspaceOp::SnapshotMaterialize { .. }
                | WorkspaceOp::SnapshotDelete { .. }
                | WorkspaceOp::ForkDiscard { .. }
        )
    }

    /// The stable name of the operation, for logs and the command's verb.
    pub fn name(&self) -> &'static str {
        match self {
            WorkspaceOp::Stat { .. } => "stat",
            WorkspaceOp::Read { .. } => "read",
            WorkspaceOp::Write { .. } => "write",
            WorkspaceOp::List { .. } => "list",
            WorkspaceOp::Inspect { .. } => "inspect",
            WorkspaceOp::AppendMilestoneEntry { .. } => "append_milestone_entry",
            WorkspaceOp::SnapshotCreate { .. } => "snapshot_create",
            WorkspaceOp::SnapshotManifest { .. } => "snapshot_manifest",
            WorkspaceOp::SnapshotBlob { .. } => "snapshot_blob",
            WorkspaceOp::SnapshotMaterialize { .. } => "snapshot_materialize",
            WorkspaceOp::ListHashed { .. } => "list_hashed",
            WorkspaceOp::Remove { .. } => "remove",
            WorkspaceOp::SessionConversation {} => "session_conversation",
            WorkspaceOp::SnapshotDiff { .. } => "snapshot_diff",
            WorkspaceOp::SnapshotDelete { .. } => "snapshot_delete",
            WorkspaceOp::ForkDiscard { .. } => "fork_discard",
        }
    }
}

/// What kind of filesystem object an entry is. A link is reported as a link,
/// never as what it points at.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEntryKind {
    File,
    Directory,
    Link,
    Other,
}

/// One filesystem entry, relative to the workspace root.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceEntry {
    /// `/`-separated, relative to the root.
    pub path: String,
    pub kind: WorkspaceEntryKind,
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_nanos: Option<u64>,
    /// Lowercase hex BLAKE3 of a regular file's content, when the operation
    /// read it (read and write results).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

/// The result of one [`WorkspaceOp`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorkspaceResult {
    /// `Stat` and `Write`.
    Entry(WorkspaceEntry),
    /// `Stat`, `Read` or `List` of a path that does not exist below an
    /// existing root: an answer, not an error, so a durable command reading
    /// an absent file is not a failed command.
    Missing { path: String },
    /// `Read`: the entry and its content.
    File {
        entry: WorkspaceEntry,
        /// Base64-STANDARD-encoded content.
        bytes_b64: String,
    },
    /// `List`.
    Listing {
        entries: Vec<WorkspaceEntry>,
        /// More entries existed than `max_entries`.
        #[serde(default)]
        truncated: bool,
    },
    /// `Inspect` and the snapshot operations: a REST contract body, serialized
    /// so this protocol crate stays independent of the REST contract.
    Json { body_json: String },
    /// `SnapshotBlob`.
    Bytes {
        /// Base64-STANDARD-encoded content.
        bytes_b64: String,
    },
}

/// Why a relative workspace path is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRefusal(pub String);

impl std::fmt::Display for PathRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validate a workspace-relative `path` for `scope` and return its components.
///
/// The rule is lexical and platform-independent, so the server and the
/// executor (whatever its OS) agree on it: `/`-separated, non-empty, no empty,
/// `.` or `..` component, no leading `/`, no drive or UNC prefix (`C:`), no
/// backslash, NUL or control character, and at most 4096 bytes. With
/// [`WorkspaceScope::TaskState`] the first component must be
/// [`TASK_STATE_DIRECTORY`]. A [`WorkspaceOp::List`] of the root itself names
/// `""` or `"."`; this function refuses both, and the caller handles the root
/// explicitly.
pub fn validate_relative_path(path: &str, scope: WorkspaceScope) -> Result<Vec<&str>, PathRefusal> {
    if path.is_empty() {
        return Err(PathRefusal("the path is empty".to_string()));
    }
    if path.len() > 4096 {
        return Err(PathRefusal(
            "the path is longer than 4096 bytes".to_string(),
        ));
    }
    if path.chars().any(|ch| ch.is_control() || ch == '\\') {
        return Err(PathRefusal(format!(
            "the path {path:?} contains a backslash or a control character"
        )));
    }
    if path.starts_with('/') {
        return Err(PathRefusal(format!(
            "the path {path:?} is absolute; workspace paths are relative to the workspace root"
        )));
    }
    let components: Vec<&str> = path.split('/').collect();
    for component in &components {
        match *component {
            "" => {
                return Err(PathRefusal(format!(
                    "the path {path:?} has an empty component"
                )));
            }
            "." | ".." => {
                return Err(PathRefusal(format!(
                    "the path {path:?} has a '{component}' component"
                )));
            }
            _ => {}
        }
        if component.contains(':') {
            // A drive prefix (`C:`) or an NTFS alternate data stream
            // (`file:stream`) both name something other than the plain file.
            return Err(PathRefusal(format!(
                "the path {path:?} has a component with ':' (a drive prefix or a stream name)"
            )));
        }
    }
    if scope == WorkspaceScope::TaskState && components.first() != Some(&TASK_STATE_DIRECTORY) {
        return Err(PathRefusal(format!(
            "the path {path:?} is outside the task state directory '{TASK_STATE_DIRECTORY}/'"
        )));
    }
    Ok(components)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_are_confined_lexically() {
        let state = WorkspaceScope::TaskState;
        let any = WorkspaceScope::Workspace;
        assert_eq!(
            validate_relative_path(".ah/memory/notes.md", state).expect("a task-state path"),
            vec![".ah", "memory", "notes.md"]
        );
        assert!(validate_relative_path("src/lib.rs", any).is_ok());
        for refused in [
            "",
            "/etc/passwd",
            "../x",
            ".ah/../src",
            ".ah/./x",
            ".ah//x",
            ".ah/",
            "C:/Windows",
            "C:x",
            ".ah\\x",
            "..\\..\\x",
            ".ah/x\0",
            ".ah/a:stream",
            ".",
        ] {
            assert!(
                validate_relative_path(refused, any).is_err(),
                "{refused:?} must be refused"
            );
        }
        assert!(
            validate_relative_path("src/lib.rs", state).is_err(),
            "a task-state operation never reaches outside .ah/"
        );
        assert!(validate_relative_path(".ahx/notes", state).is_err());
    }

    #[test]
    fn writes_and_snapshots_are_not_idempotent() {
        assert!(
            !WorkspaceOp::Write {
                path: ".ah/x".into(),
                bytes_b64: String::new(),
                append: true,
                expect: None,
                max_bytes: 1,
            }
            .is_idempotent()
        );
        assert!(!WorkspaceOp::SnapshotCreate { name: None }.is_idempotent());
        assert!(
            !WorkspaceOp::Remove {
                path: ".ah/x".into(),
                expect: None,
            }
            .is_idempotent()
        );
        assert!(
            !WorkspaceOp::SnapshotDelete {
                snapshot_id: "s".into()
            }
            .is_idempotent()
        );
        assert!(
            !WorkspaceOp::ForkDiscard {
                child_session_id: "c".into()
            }
            .is_idempotent()
        );
        assert!(WorkspaceOp::SessionConversation {}.is_idempotent());
        assert!(
            WorkspaceOp::ListHashed {
                scope: WorkspaceScope::TaskState,
                path: ".ah".into(),
                max_depth: 1,
                max_entries: 1,
            }
            .is_idempotent()
        );
        assert!(
            WorkspaceOp::Read {
                scope: WorkspaceScope::TaskState,
                path: ".ah/x".into(),
                max_bytes: 1,
            }
            .is_idempotent()
        );
    }

    #[test]
    fn operations_round_trip_with_their_tags() {
        let op = WorkspaceOp::Write {
            path: ".ah/graph/graph.json".into(),
            bytes_b64: "e30=".into(),
            append: false,
            expect: Some(WorkspaceExpectation::Blake3 { hash: "ab".into() }),
            max_bytes: 10,
        };
        let json = serde_json::to_string(&op).expect("serialize");
        assert!(json.contains(r#""op":"write""#), "{json}");
        assert_eq!(
            serde_json::from_str::<WorkspaceOp>(&json).expect("decode"),
            op
        );
        let fork = WorkspaceOp::SnapshotMaterialize {
            snapshot_id: "s".into(),
            purpose: MaterializePurpose::Fork {
                child_session_id: "c".into(),
                branch_name: None,
            },
        };
        let json = serde_json::to_string(&fork).expect("serialize");
        assert!(json.contains(r#""purpose":"fork""#), "{json}");
        assert_eq!(
            serde_json::from_str::<WorkspaceOp>(&json).expect("decode"),
            fork
        );
    }
}
