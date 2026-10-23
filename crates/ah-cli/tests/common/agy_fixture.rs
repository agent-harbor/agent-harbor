// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synthetic AntiGravity (`agy`) data-root builder for session-migration tests.
//!
//! Builds, in a caller-owned directory, the on-disk layout that `agy` writes
//! with `--app_data_dir=antigravity` (see
//! `docs/research/AntiGravity-Session-File-Format.md` and
//! `specs/Native-Session-Migration.md` §"Verification outline"):
//!
//! ```text
//! <home>/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl       (lossy: `truncated_fields`)
//! <home>/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript_full.jsonl  (complete)
//! <home>/.gemini/antigravity/conversations/<id>.db                                    (SQLite + protobuf)
//! <home>/.gemini/antigravity-cli/brain/<id> -> <home>/.gemini/antigravity/brain/<id>  (symlink)
//! ```
//!
//! [`AgyLayout`] selects the other layouts: [`AgyLayout::CliRootOnly`] is what
//! `agy` writes *without* `--app_data_dir` (its default, observed with 1.3.6):
//! real `brain/<id>` and `conversations/` directories directly under
//! `<home>/.gemini/antigravity-cli/`, and no symlink. [`AgyLayout::Root`]
//! places the conversation under an arbitrary data root, for
//! `--agy-data-dir` and `--app_data_dir=<custom>`.
//!
//! Everything is synthetic. Nothing here is copied from a real conversation:
//! real `~/.gemini` stores hold private history. Only the *structure* was
//! confirmed against a local `agy` 1.3.6 install:
//!
//! - The SQLite DDL below is the DDL `agy` creates, verbatim.
//! - `trajectory_metadata_blob.data` (row `id = 'main'`) is an
//!   `exa.cortex_pb.CortexTrajectoryMetadata` message. Its field numbers were
//!   read from the descriptor embedded in the `agy` binary: field 1 is
//!   `repeated CortexWorkspaceMetadata workspaces`, whose field 1 is the
//!   `workspace_folder_absolute_uri` string (a `file://` URI); field 7 is
//!   `repeated string workspace_uris`; field 6 is `root_conversation_id`;
//!   field 18 is `project_id`. A real single-workspace conversation sets the
//!   same URI in `workspaces[0].workspace_folder_absolute_uri` and
//!   `workspace_uris[0]`, and `root_conversation_id` equals the conversation ID.
//! - `steps.status` holds `CortexStepStatus` values and `steps.step_type`
//!   holds `CortexStepType` values, from the same descriptor (constants below).
//!
//! The transcript lines follow the shape documented in the research file:
//! `step_index`, `source`, `type`, `status`, `created_at`, and optional
//! `content`, `thinking`, `tool_calls` (whose `args` values are JSON-encoded
//! strings) and, in `transcript.jsonl` only, `truncated_fields`.
//!
//! The builder is shared by the M0–M5 session-migration tests, so its knobs
//! cover what later milestones need: no workspace, several workspaces, no
//! `transcript_full.jsonl`, a caller-chosen first-user-message marker, and a
//! stale-transcript mode for the "prefer `steps.status`" rule of R7.

#![allow(dead_code)] // each test binary that includes this module uses a subset

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use prost::Message;
use serde_json::{Value, json};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Vendor enums (from the descriptor embedded in `agy` 1.3.6)
// ---------------------------------------------------------------------------

/// `CortexStepStatus` values stored in `steps.status`.
pub mod step_status {
    pub const UNSPECIFIED: i64 = 0;
    pub const PENDING: i64 = 1;
    pub const RUNNING: i64 = 2;
    pub const DONE: i64 = 3;
    pub const CANCELED: i64 = 6;
    pub const ERROR: i64 = 7;
}

/// `CortexStepType` values stored in `steps.step_type`.
pub mod step_type {
    pub const VIEW_FILE: i64 = 8;
    pub const USER_INPUT: i64 = 14;
    pub const PLANNER_RESPONSE: i64 = 15;
    pub const RUN_COMMAND: i64 = 21;
    pub const SYSTEM_MESSAGE: i64 = 101;
    pub const GENERIC: i64 = 132;
}

/// Field length above which `transcript.jsonl` elides a field and lists it in
/// `truncated_fields`. The real limit is not documented; any limit that the
/// long fixture step exceeds exercises the same code path.
pub const TRUNCATION_LIMIT: usize = 256;

// ---------------------------------------------------------------------------
// Protobuf messages (subset of exa.cortex_pb, wire-compatible)
// ---------------------------------------------------------------------------

/// `exa.cortex_pb.CortexWorkspaceMetadata` (subset).
#[derive(Clone, PartialEq, prost::Message)]
pub struct CortexWorkspaceMetadata {
    #[prost(string, tag = "1")]
    pub workspace_folder_absolute_uri: String,
    #[prost(string, tag = "2")]
    pub git_root_absolute_uri: String,
}

/// `google.protobuf.Timestamp`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Timestamp {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

/// `exa.cortex_pb.CortexTrajectoryMetadata` (subset): the message stored in
/// `trajectory_metadata_blob.data`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct CortexTrajectoryMetadata {
    #[prost(message, repeated, tag = "1")]
    pub workspaces: Vec<CortexWorkspaceMetadata>,
    #[prost(message, optional, tag = "2")]
    pub created_at: Option<Timestamp>,
    #[prost(string, tag = "3")]
    pub initialization_state_id: String,
    #[prost(string, tag = "6")]
    pub root_conversation_id: String,
    #[prost(string, repeated, tag = "7")]
    pub workspace_uris: Vec<String>,
    #[prost(string, tag = "18")]
    pub project_id: String,
}

/// The step-payload subset `agy` mirrors into the `steps` columns: field 1 is
/// `step_type`, field 4 is `status` (research doc §"conversations/<id>.db").
#[derive(Clone, PartialEq, prost::Message)]
pub struct StepPayload {
    #[prost(int64, tag = "1")]
    pub step_type: i64,
    #[prost(int64, tag = "4")]
    pub status: i64,
}

/// The `agy` 1.3.6 conversation-store DDL, verbatim.
const CONVERSATION_DB_DDL: &str = r#"
CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` integer,`source` integer,PRIMARY KEY (`trajectory_id`));
CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL DEFAULT 0,`status` integer NOT NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,`render_info` blob,`step_payload` blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE INDEX `idx_steps_status` ON `steps`(`status`);
CREATE INDEX `idx_steps_step_type` ON `steps`(`step_type`);
CREATE TABLE `gen_metadata` (`idx` integer,`data` blob,`size` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE TABLE `executor_metadata` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `parent_references` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT "main",`data` blob,PRIMARY KEY (`id`));
CREATE TABLE `battle_mode_infos` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
"#;

// ---------------------------------------------------------------------------
// Home / data roots
// ---------------------------------------------------------------------------

/// A synthetic `$HOME` holding the two AntiGravity data roots.
///
/// Pass [`AgyHome::home`] as `HOME` to the process under test so that bare-ID
/// lookup and data-root detection never see the real `~/.gemini`.
#[derive(Debug, Clone)]
pub struct AgyHome {
    /// The directory to export as `HOME`.
    pub home: PathBuf,
    /// `<home>/.gemini`.
    pub gemini: PathBuf,
    /// `<home>/.gemini/antigravity`: the root `agy --app_data_dir=antigravity`
    /// writes to.
    pub data_root: PathBuf,
    /// `<home>/.gemini/antigravity-cli`: `agy`'s default root. In the default
    /// fixture layout it holds only symlinks into [`AgyHome::data_root`];
    /// [`AgyLayout::CliRootOnly`] conversations live in it directly.
    pub cli_root: PathBuf,
}

impl AgyHome {
    /// Create the root directories under `dir` (which must exist). The path is
    /// canonicalized so that assertions compare against what the CLI resolves
    /// (on macOS the temp dir lives behind the `/var -> /private/var` link).
    pub fn create(dir: &Path) -> Result<Self> {
        let dir = std::fs::canonicalize(dir)
            .with_context(|| format!("canonicalize fixture dir {}", dir.display()))?;
        let home = dir.join("home");
        let gemini = home.join(".gemini");
        let data_root = gemini.join("antigravity");
        let cli_root = gemini.join("antigravity-cli");
        for d in [
            &data_root.join("brain"),
            &data_root.join("conversations"),
            &cli_root.join("brain"),
        ] {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(Self {
            home,
            gemini,
            data_root,
            cli_root,
        })
    }

    /// Materialize one conversation described by `spec`.
    pub fn add_conversation(&self, spec: AgyConversationSpec) -> Result<AgyConversation> {
        spec.build(self)
    }
}

// ---------------------------------------------------------------------------
// Conversation spec (builder)
// ---------------------------------------------------------------------------

/// Which workspaces the conversation database records.
#[derive(Debug, Clone)]
pub enum WorkspaceSpec {
    /// No workspace at all: the database carries no `file://` URI.
    None,
    /// Create `count` workspace directories under the fixture dir and record
    /// each one.
    Created { count: usize },
    /// Record these paths verbatim (they need not exist; use this for the
    /// "missing cwd" cases).
    Paths(Vec<PathBuf>),
}

/// Which data root the conversation is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyLayout {
    /// `agy --app_data_dir=antigravity`: everything under
    /// `<home>/.gemini/antigravity/`, plus the `antigravity-cli/brain/<id>`
    /// symlink into it (unless `without_cli_symlink`).
    AppDataDirWithCliSymlink,
    /// `agy` without `--app_data_dir`: real directories under
    /// `<home>/.gemini/antigravity-cli/`, no symlink.
    CliRootOnly,
    /// Real directories under this data root, no symlink.
    Root(PathBuf),
}

/// Describes one synthetic conversation. Defaults: a fresh v4 ID, one created
/// workspace, both transcripts, the CLI symlink, the conversation database,
/// and a unique first-user-message marker.
#[derive(Debug, Clone)]
pub struct AgyConversationSpec {
    layout: AgyLayout,
    conversation_id: Uuid,
    workspaces: WorkspaceSpec,
    with_transcript_full: bool,
    with_truncated_transcript: bool,
    with_database: bool,
    with_cli_symlink: bool,
    first_user_marker: String,
    stale_transcript_statuses: bool,
    with_live_state: bool,
}

impl Default for AgyConversationSpec {
    fn default() -> Self {
        let conversation_id = Uuid::new_v4();
        Self {
            layout: AgyLayout::AppDataDirWithCliSymlink,
            conversation_id,
            workspaces: WorkspaceSpec::Created { count: 1 },
            with_transcript_full: true,
            with_truncated_transcript: true,
            with_database: true,
            with_cli_symlink: true,
            first_user_marker: format!("AGY-FIXTURE-FIRST-USER-{}", conversation_id.simple()),
            stale_transcript_statuses: false,
            with_live_state: true,
        }
    }
}

impl AgyConversationSpec {
    pub fn new() -> Self {
        Self::default()
    }

    /// Write the conversation in `layout` (the default is
    /// [`AgyLayout::AppDataDirWithCliSymlink`]).
    pub fn with_layout(mut self, layout: AgyLayout) -> Self {
        self.layout = layout;
        self
    }

    /// Use a specific conversation ID (the default is a fresh v4 UUID).
    pub fn conversation_id(mut self, id: Uuid) -> Self {
        self.conversation_id = id;
        self
    }

    /// Record no workspace in the conversation database.
    pub fn without_workspace(mut self) -> Self {
        self.workspaces = WorkspaceSpec::None;
        self
    }

    /// Create and record `count` workspaces.
    pub fn with_workspaces(mut self, count: usize) -> Self {
        self.workspaces = WorkspaceSpec::Created { count };
        self
    }

    /// Record these workspace paths verbatim, without creating them.
    pub fn with_workspace_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.workspaces = WorkspaceSpec::Paths(paths);
        self
    }

    /// Omit `transcript_full.jsonl` (the lossy-fallback case).
    pub fn without_transcript_full(mut self) -> Self {
        self.with_transcript_full = false;
        self
    }

    /// Omit the truncated `transcript.jsonl`.
    pub fn without_truncated_transcript(mut self) -> Self {
        self.with_truncated_transcript = false;
        self
    }

    /// Omit `conversations/<id>.db` (the "transcript only" liveness fallback).
    pub fn without_database(mut self) -> Self {
        self.with_database = false;
        self
    }

    /// Omit the `antigravity-cli/brain/<id>` symlink.
    pub fn without_cli_symlink(mut self) -> Self {
        self.with_cli_symlink = false;
        self
    }

    /// Use `marker` as the unique text of the first user message.
    pub fn first_user_marker(mut self, marker: impl Into<String>) -> Self {
        self.first_user_marker = marker.into();
        self
    }

    /// Make the transcript mirror lag the database: the finished one-shot's
    /// announcing step still says `RUNNING` in both transcripts while
    /// `steps.status` says `DONE`. A converter that honors R7's "read the
    /// authoritative `steps.status`" rule reports it as finished; one that
    /// reads only the transcript reports it as live.
    pub fn with_stale_transcript_statuses(mut self) -> Self {
        self.stale_transcript_statuses = true;
        self
    }

    /// Leave out every schedule and background command (steps 4-15 of the
    /// default script), so the conversation has no live state at all. The
    /// [`AgyConversation::live_state`] values then describe tasks that are
    /// not in the transcript.
    pub fn without_live_state(mut self) -> Self {
        self.with_live_state = false;
        self
    }

    fn build(self, home: &AgyHome) -> Result<AgyConversation> {
        let id = self.conversation_id;
        let id_str = id.to_string();
        let fixture_dir = home.home.parent().context("fixture home has a parent")?.to_path_buf();

        let workspaces = match &self.workspaces {
            WorkspaceSpec::None => Vec::new(),
            WorkspaceSpec::Created { count } => {
                let mut out = Vec::with_capacity(*count);
                for n in 0..*count {
                    let dir = fixture_dir
                        .join("workspaces")
                        .join(format!("ws-{}-{n}", id.simple()))
                        .join("project");
                    std::fs::create_dir_all(&dir)
                        .with_context(|| format!("create workspace {}", dir.display()))?;
                    out.push(std::fs::canonicalize(&dir)?);
                }
                out
            }
            WorkspaceSpec::Paths(paths) => paths.clone(),
        };

        // The data root the conversation lives in, and whether the CLI root
        // gets a symlink to its brain directory.
        let (data_root, with_cli_symlink) = match &self.layout {
            AgyLayout::AppDataDirWithCliSymlink => (home.data_root.clone(), self.with_cli_symlink),
            AgyLayout::CliRootOnly => (home.cli_root.clone(), false),
            AgyLayout::Root(root) => (root.clone(), false),
        };
        std::fs::create_dir_all(data_root.join("conversations"))
            .with_context(|| format!("create {}", data_root.display()))?;
        let brain_dir = data_root.join("brain").join(&id_str);
        let logs_dir = brain_dir.join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir)
            .with_context(|| format!("create {}", logs_dir.display()))?;
        std::fs::create_dir_all(brain_dir.join("scratch"))?;

        let script = FixtureScript::new(
            &self.first_user_marker,
            workspaces.first().map(PathBuf::as_path),
            self.stale_transcript_statuses,
            self.with_live_state,
        );

        let transcript_path = logs_dir.join("transcript.jsonl");
        let transcript_full_path = logs_dir.join("transcript_full.jsonl");
        if self.with_transcript_full {
            std::fs::write(&transcript_full_path, script.render(false))
                .with_context(|| format!("write {}", transcript_full_path.display()))?;
        }
        if self.with_truncated_transcript {
            std::fs::write(&transcript_path, script.render(true))
                .with_context(|| format!("write {}", transcript_path.display()))?;
        }

        let db_path = data_root.join("conversations").join(format!("{id_str}.db"));
        if self.with_database {
            write_conversation_db(&db_path, &id_str, &workspaces, &script)?;
        }

        // Without a symlink the CLI-root path is the brain directory itself in
        // the CLI-only layout, and simply absent otherwise.
        let cli_brain_link = home.cli_root.join("brain").join(&id_str);
        if with_cli_symlink {
            symlink_dir(&brain_dir, &cli_brain_link)?;
        }

        Ok(AgyConversation {
            conversation_id: id,
            brain_dir,
            logs_dir,
            transcript_path,
            transcript_full_path,
            db_path,
            cli_brain_link,
            workspaces,
            first_user_marker: self.first_user_marker,
            full_only_marker: script.full_only_marker.clone(),
            live_state: script.live_state.clone(),
            has_transcript_full: self.with_transcript_full,
            has_truncated_transcript: self.with_truncated_transcript,
            has_database: self.with_database,
            has_cli_symlink: with_cli_symlink,
            data_root,
        })
    }
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)
        .with_context(|| format!("symlink {} -> {}", link.display(), target.display()))
}

#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path) -> Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
        .with_context(|| format!("symlink {} -> {}", link.display(), target.display()))
}

// ---------------------------------------------------------------------------
// The built conversation
// ---------------------------------------------------------------------------

/// One schedule or background task in the fixture, with the values a
/// live-state report (R7) must carry for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureTask {
    /// The ID `agy` announced in `background task with task id: <id>`.
    pub task_id: String,
    /// Cron expression (recurring), or `None`.
    pub cron_expression: Option<String>,
    /// `DurationSeconds` (one-shot), or `None`.
    pub duration_seconds: Option<u64>,
    /// `TimerCondition` (one-shot), or `None`.
    pub timer_condition: Option<String>,
    /// The scheduled prompt, or the command line for a background command.
    pub prompt_or_command: String,
    /// `step_index` of the `PLANNER_RESPONSE` that made the call.
    pub call_step_index: u64,
}

/// The fixture's schedules, one per R7 liveness state.
#[derive(Debug, Clone)]
pub struct FixtureLiveState {
    /// A recurring `schedule` whose task is still `RUNNING`: must be re-armed.
    pub running_cron: FixtureTask,
    /// A recurring `schedule` later ended by `manage_task` `kill`: must be absent.
    pub killed_cron: FixtureTask,
    /// A one-shot wait whose task finished (`DONE`): must be absent.
    pub finished_one_shot: FixtureTask,
    /// A one-shot `TimerCondition` wait on a running background task: dropped.
    pub running_one_shot: FixtureTask,
    /// A background `run_command` still `RUNNING`: dropped.
    pub background_command: FixtureTask,
}

/// A materialized conversation and every path a test may need.
#[derive(Debug, Clone)]
pub struct AgyConversation {
    pub conversation_id: Uuid,
    /// The data root the conversation was written to.
    pub data_root: PathBuf,
    /// `<data_root>/brain/<id>`.
    pub brain_dir: PathBuf,
    /// `<brain_dir>/.system_generated/logs`.
    pub logs_dir: PathBuf,
    /// `<logs_dir>/transcript.jsonl` (may not exist, see `has_truncated_transcript`).
    pub transcript_path: PathBuf,
    /// `<logs_dir>/transcript_full.jsonl` (may not exist, see `has_transcript_full`).
    pub transcript_full_path: PathBuf,
    /// `<data_root>/conversations/<id>.db` (may not exist, see `has_database`).
    pub db_path: PathBuf,
    /// `<cli_root>/brain/<id>`: a symlink to `brain_dir` in the default
    /// layout, `brain_dir` itself in [`AgyLayout::CliRootOnly`].
    pub cli_brain_link: PathBuf,
    /// Workspace directories recorded in the database, in order.
    pub workspaces: Vec<PathBuf>,
    /// Unique text inside the first user message.
    pub first_user_marker: String,
    /// Unique text that appears only in `transcript_full.jsonl`: the truncated
    /// transcript elides the field that carries it.
    pub full_only_marker: String,
    pub live_state: FixtureLiveState,
    pub has_transcript_full: bool,
    pub has_truncated_transcript: bool,
    pub has_database: bool,
    pub has_cli_symlink: bool,
}

impl AgyConversation {
    /// The conversation ID as the hyphenated string `agy` uses.
    pub fn id(&self) -> String {
        self.conversation_id.to_string()
    }

    /// The transcript R1 resolves to: the full one when present.
    pub fn resolved_transcript(&self) -> &Path {
        if self.has_transcript_full {
            &self.transcript_full_path
        } else {
            &self.transcript_path
        }
    }
}

// ---------------------------------------------------------------------------
// Transcript script
// ---------------------------------------------------------------------------

/// One transcript step plus the database status that backs it.
#[derive(Debug, Clone)]
struct FixtureStep {
    value: Value,
    step_type: i64,
    db_status: i64,
}

struct FixtureScript {
    steps: Vec<FixtureStep>,
    full_only_marker: String,
    live_state: FixtureLiveState,
}

/// `agy` double-encodes tool-call argument values: each value is a JSON
/// document in a string.
fn encoded_args(args: &[(&str, Value)]) -> Value {
    let map = args
        .iter()
        .map(|(key, value)| ((*key).to_string(), Value::String(value.to_string())))
        .collect::<serde_json::Map<_, _>>();
    Value::Object(map)
}

fn status_name(status: i64) -> &'static str {
    match status {
        step_status::RUNNING => "RUNNING",
        _ => "DONE",
    }
}

impl FixtureScript {
    fn new(
        first_user_marker: &str,
        workspace: Option<&Path>,
        stale_transcript: bool,
        with_live_state: bool,
    ) -> Self {
        let ws = workspace
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "/nonexistent/agy-fixture-workspace".to_string());
        let unique = Uuid::new_v4().simple().to_string();
        let full_only_marker = format!("AGY-FIXTURE-FULL-ONLY-{unique}");
        let task = |name: &str| format!("task-{name}-{}", &unique[..8]);

        let live_state = FixtureLiveState {
            running_cron: FixtureTask {
                task_id: task("cron-running"),
                cron_expression: Some("*/10 * * * *".into()),
                duration_seconds: None,
                timer_condition: None,
                prompt_or_command: "Check the fleet campaign progress and report".into(),
                call_step_index: 4,
            },
            killed_cron: FixtureTask {
                task_id: task("cron-killed"),
                cron_expression: Some("*/15 * * * *".into()),
                duration_seconds: None,
                timer_condition: None,
                prompt_or_command: "Poll the retired dashboard".into(),
                call_step_index: 6,
            },
            finished_one_shot: FixtureTask {
                task_id: task("oneshot-finished"),
                cron_expression: None,
                duration_seconds: Some(60),
                timer_condition: Some("never".into()),
                prompt_or_command: "Remind me to re-read the plan".into(),
                call_step_index: 10,
            },
            background_command: FixtureTask {
                task_id: task("bg-command"),
                cron_expression: None,
                duration_seconds: None,
                timer_condition: None,
                prompt_or_command: "cargo build --release".into(),
                call_step_index: 12,
            },
            running_one_shot: FixtureTask {
                task_id: task("oneshot-running"),
                cron_expression: None,
                duration_seconds: Some(600),
                timer_condition: None, // set below: it waits on the background command
                prompt_or_command: "Check the release build".into(),
                call_step_index: 14,
            },
        };
        let mut live_state = live_state;
        live_state.running_one_shot.timer_condition =
            Some(live_state.background_command.task_id.clone());
        let ls = &live_state;

        let mut steps = Vec::new();
        let mut push = |source: &str,
                        kind: &str,
                        step_type: i64,
                        db_status: i64,
                        transcript_status: i64,
                        extra: Value| {
            let index = steps.len() as u64;
            let mut value = json!({
                "step_index": index,
                "source": source,
                "type": kind,
                "status": status_name(transcript_status),
                "created_at": format!("2026-10-16T09:{:02}:{:02}Z", index / 60, index % 60),
            });
            if let (Value::Object(map), Value::Object(extra)) = (&mut value, extra) {
                map.extend(extra);
            }
            steps.push(FixtureStep {
                value,
                step_type,
                db_status,
            });
        };
        let done = step_status::DONE;
        let running = step_status::RUNNING;
        let planner = |content: &str, tool: &str, args: &[(&str, Value)]| {
            json!({
                "content": content,
                "thinking": format!("Deciding to call {tool}."),
                "tool_calls": [{"name": tool, "args": encoded_args(args)}],
            })
        };
        let announce = |task_id: &str| {
            json!({"content": format!(
                "Scheduled successfully. Started background task with task id: {task_id}"
            )})
        };

        // 0: user turn, wrapped in the envelope agy writes.
        push(
            "USER_EXPLICIT",
            "USER_INPUT",
            step_type::USER_INPUT,
            done,
            done,
            json!({
                "content": format!(
                    "<USER_REQUEST>\n{first_user_marker}: keep the synthetic fleet campaign moving.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-16T12:00:00+03:00\n</ADDITIONAL_METADATA>"
                )
            }),
        );
        // 1: prompt scaffolding.
        push(
            "SYSTEM",
            "SYSTEM_MESSAGE",
            step_type::SYSTEM_MESSAGE,
            done,
            done,
            json!({
                "content": "Synthetic system scaffolding."
            }),
        );
        // 2-3: a planner step and a tool result long enough to be truncated.
        push(
            "MODEL",
            "PLANNER_RESPONSE",
            step_type::PLANNER_RESPONSE,
            done,
            done,
            planner(
                "I will read the plan first.",
                "view_file",
                &[
                    ("AbsolutePath", json!(format!("{ws}/PLAN.md"))),
                    ("toolAction", json!("Reading the plan")),
                    ("toolSummary", json!("Read PLAN.md")),
                ],
            ),
        );
        let long_body = format!(
            "{}\n{full_only_marker}\n",
            "Synthetic plan line. ".repeat(TRUNCATION_LIMIT / 10)
        );
        push(
            "MODEL",
            "VIEW_FILE",
            step_type::VIEW_FILE,
            done,
            done,
            json!({ "content": long_body }),
        );
        // 4-15: the five liveness states (left out by `without_live_state`).
        if with_live_state {
            // 4-5: recurring cron, still running.
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "Setting up the progress cron.",
                    "schedule",
                    &[
                        (
                            "CronExpression",
                            json!(ls.running_cron.cron_expression.clone().unwrap()),
                        ),
                        ("Prompt", json!(ls.running_cron.prompt_or_command)),
                        ("IsDaemon", json!(false)),
                    ],
                ),
            );
            push(
                "MODEL",
                "GENERIC",
                step_type::GENERIC,
                running,
                running,
                announce(&ls.running_cron.task_id),
            );
            // 6-9: recurring cron, later killed. Its announcing step keeps saying
            // RUNNING in both stores; only the later kill ends it.
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "Setting up the dashboard poll.",
                    "schedule",
                    &[
                        (
                            "CronExpression",
                            json!(ls.killed_cron.cron_expression.clone().unwrap()),
                        ),
                        ("Prompt", json!(ls.killed_cron.prompt_or_command)),
                    ],
                ),
            );
            push(
                "MODEL",
                "GENERIC",
                step_type::GENERIC,
                running,
                running,
                announce(&ls.killed_cron.task_id),
            );
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "The dashboard is retired; stopping its poll.",
                    "manage_task",
                    &[
                        ("Action", json!("kill")),
                        ("TaskId", json!(ls.killed_cron.task_id)),
                    ],
                ),
            );
            push(
                "MODEL",
                "GENERIC",
                step_type::GENERIC,
                done,
                done,
                json!({
                    "content": format!("Killed task {}", ls.killed_cron.task_id)
                }),
            );
            // 10-11: one-shot that already fired.
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "A short reminder.",
                    "schedule",
                    &[
                        (
                            "DurationSeconds",
                            json!(ls.finished_one_shot.duration_seconds.unwrap().to_string()),
                        ),
                        ("Prompt", json!(ls.finished_one_shot.prompt_or_command)),
                        (
                            "TimerCondition",
                            json!(ls.finished_one_shot.timer_condition.clone().unwrap()),
                        ),
                    ],
                ),
            );
            let finished_transcript_status = if stale_transcript { running } else { done };
            push(
                "MODEL",
                "GENERIC",
                step_type::GENERIC,
                done,
                finished_transcript_status,
                announce(&ls.finished_one_shot.task_id),
            );
            // 12-13: background command, still running (no `Completed At`).
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "Starting the release build in the background.",
                    "run_command",
                    &[
                        (
                            "CommandLine",
                            json!(ls.background_command.prompt_or_command),
                        ),
                        ("Cwd", json!(ws)),
                        ("WaitMsBeforeAsync", json!("500")),
                    ],
                ),
            );
            push(
                "MODEL",
                "RUN_COMMAND",
                step_type::RUN_COMMAND,
                running,
                running,
                json!({
                    "content": format!(
                        "Created At: 2026-10-16T12:00:12+03:00\nCompleted At: unspecified\n\n\tThe command is running in the background with task id: {}",
                        ls.background_command.task_id
                    )
                }),
            );
            // 14-15: one-shot TimerCondition wait on the background command.
            push(
                "MODEL",
                "PLANNER_RESPONSE",
                step_type::PLANNER_RESPONSE,
                done,
                done,
                planner(
                    "I will check on the build when it finishes.",
                    "schedule",
                    &[
                        (
                            "DurationSeconds",
                            json!(ls.running_one_shot.duration_seconds.unwrap().to_string()),
                        ),
                        ("Prompt", json!(ls.running_one_shot.prompt_or_command)),
                        (
                            "TimerCondition",
                            json!(ls.running_one_shot.timer_condition.clone().unwrap()),
                        ),
                    ],
                ),
            );
            push(
                "MODEL",
                "GENERIC",
                step_type::GENERIC,
                running,
                running,
                announce(&ls.running_one_shot.task_id),
            );
        }
        // 16: closing assistant prose.
        push(
            "MODEL",
            "PLANNER_RESPONSE",
            step_type::PLANNER_RESPONSE,
            done,
            done,
            json!({
                "content": "Everything is scheduled; waiting for the build."
            }),
        );

        Self {
            steps,
            full_only_marker,
            live_state,
        }
    }

    /// Render the transcript. With `truncate`, fields longer than
    /// [`TRUNCATION_LIMIT`] are cut and named in `truncated_fields`, as
    /// `transcript.jsonl` does; without it, the complete content is written,
    /// as in `transcript_full.jsonl`.
    fn render(&self, truncate: bool) -> String {
        let mut out = String::new();
        for step in &self.steps {
            let mut value = step.value.clone();
            if truncate {
                let mut truncated = Vec::new();
                if let Value::Object(map) = &mut value {
                    for field in ["content", "thinking"] {
                        if let Some(Value::String(text)) = map.get_mut(field) {
                            if text.len() > TRUNCATION_LIMIT {
                                let mut cut = TRUNCATION_LIMIT;
                                while !text.is_char_boundary(cut) {
                                    cut -= 1;
                                }
                                text.truncate(cut);
                                truncated.push(Value::String(field.to_string()));
                            }
                        }
                    }
                    if !truncated.is_empty() {
                        map.insert("truncated_fields".into(), Value::Array(truncated));
                    }
                }
            }
            out.push_str(&value.to_string());
            out.push('\n');
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Conversation database
// ---------------------------------------------------------------------------

/// Encode an absolute path as a `file://` URI (RFC 8089), percent-encoding
/// every byte outside the RFC 3986 unreserved set and `/`.
pub fn file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn write_conversation_db(
    db_path: &Path,
    conversation_id: &str,
    workspaces: &[PathBuf],
    script: &FixtureScript,
) -> Result<()> {
    if db_path.exists() {
        bail!(
            "conversation database already exists: {}",
            db_path.display()
        );
    }
    let conn = rusqlite::Connection::open(db_path)
        .with_context(|| format!("create {}", db_path.display()))?;
    conn.execute_batch(CONVERSATION_DB_DDL).context("create conversation schema")?;

    // In real stores `cascade_id` is the conversation ID and `trajectory_id`
    // is a separate UUID.
    conn.execute(
        "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?1, ?2, 4, 17)",
        rusqlite::params![Uuid::new_v4().to_string(), conversation_id],
    )?;

    let uris = workspaces.iter().map(|path| file_uri(path)).collect::<Vec<_>>();
    let metadata = CortexTrajectoryMetadata {
        workspaces: uris
            .iter()
            .map(|uri| CortexWorkspaceMetadata {
                workspace_folder_absolute_uri: uri.clone(),
                git_root_absolute_uri: String::new(),
            })
            .collect(),
        created_at: Some(Timestamp {
            seconds: 1_792_141_200, // 2026-10-16T09:00:00Z
            nanos: 0,
        }),
        initialization_state_id: Uuid::new_v4().to_string(),
        root_conversation_id: conversation_id.to_string(),
        workspace_uris: uris,
        project_id: "default-cli-project".to_string(),
    };
    conn.execute(
        "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
        rusqlite::params![metadata.encode_to_vec()],
    )?;

    for (idx, step) in script.steps.iter().enumerate() {
        let payload = StepPayload {
            step_type: step.step_type,
            status: step.db_status,
        };
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                idx as i64,
                step.step_type,
                step.db_status,
                payload.encode_to_vec()
            ],
        )?;
    }
    Ok(())
}

/// Decode the workspace URIs recorded in a conversation database, through the
/// same protobuf field the real CLI uses. Used by the fixture self-check.
pub fn read_workspace_uris(db_path: &Path) -> Result<Vec<String>> {
    let conn =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let blob: Vec<u8> = conn.query_row(
        "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
        [],
        |row| row.get(0),
    )?;
    let metadata = CortexTrajectoryMetadata::decode(blob.as_slice())?;
    Ok(metadata
        .workspaces
        .into_iter()
        .map(|workspace| workspace.workspace_folder_absolute_uri)
        .collect())
}

/// `(idx, step_type, status)` rows of the `steps` table.
pub fn read_step_rows(db_path: &Path) -> Result<Vec<(i64, i64, i64)>> {
    let conn =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare("SELECT idx, step_type, status FROM steps ORDER BY idx")?;
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
