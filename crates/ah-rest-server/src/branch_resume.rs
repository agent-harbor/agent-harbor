// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The record that makes a session branch's child resume the native session
//! the forker wrote for it (`specs/Agent-Time-Travel.md`, "Session resume with
//! trim": relaunch the agent in "resume prior session" mode over the trimmed
//! session artifacts in the branch, then inject the new user message).
//!
//! `POST /sessions/{id}/branch` forks the parent's history into the child's
//! materialised workspace, but the child is launched later, by the executor,
//! from its durable session row. The record is how the executor learns which
//! session to resume: the [`LAUNCH_RESUME_LABEL`] label carries the written
//! session file and the agent-native ID it resumes by, and the executor
//! rebuilds the launch from them with
//! [`ah_core::AgentLaunchConfig::for_resumed_fork`] — the same function the
//! forker built it with — so the child gets the agent's resume arguments and
//! environment, and the injected message (its task prompt) as the turn it
//! takes.
//!
//! The label is server-owned: it is under `ah.launch.`, which every route that
//! creates a session from a caller's labels refuses
//! ([`crate::sub_session_workspace::refuse_server_owned_launch_labels`]) and a
//! branch does not inherit ([`crate::sub_session_workspace::inherited_by_branch`]).
//! It carries data, not flags: the executor derives the arguments from it, and
//! accepts it only on a session branch whose seeded session file is inside the
//! branch's own workspace ([`resume_launch_for`]).

use std::path::{Path, PathBuf};

use ah_core::{AgentLaunchConfig, AgentRestoreSupport, agent_restore_support};
use ah_rest_api_contract::Session;
use serde::{Deserialize, Serialize};

/// The label carrying a session branch's [`BranchResume`] record, as JSON.
pub const LAUNCH_RESUME_LABEL: &str = "ah.launch.resume";

/// Which native session a branch's child resumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchResume {
    /// The session file the forker wrote, inside the child's workspace.
    pub session_file_path: PathBuf,
    /// The agent-native ID the session is resumed by, for agents that resume
    /// by ID ([`AgentLaunchConfig::resume_identifier`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_identifier: Option<String>,
}

impl BranchResume {
    /// The record for a fork's launch configuration, when it resumes.
    pub fn from_launch_config(config: &AgentLaunchConfig) -> Option<Self> {
        if !config.resume_mode {
            return None;
        }
        Some(Self {
            session_file_path: config.session_file_path.clone()?,
            resume_identifier: config.resume_identifier.clone(),
        })
    }

    /// The `(key, value)` label that records it.
    pub fn to_label(&self) -> (String, String) {
        let value = serde_json::to_string(self).expect("a branch resume record serializes");
        (LAUNCH_RESUME_LABEL.to_string(), value)
    }
}

/// The launch configuration that resumes `session`'s seeded native session,
/// or `None` when the session carries no resume record.
///
/// A record is refused, never ignored, when it cannot be honoured: on a
/// session that is not a branch, on an agent launched through an ACP adapter
/// or one that cannot resume, or when the session file is not inside the
/// session's workspace (the child runs in place in the workspace the forker
/// wrote it to). Launching such a child fresh would silently drop the history
/// it was branched to continue.
pub fn resume_launch_for(session: &Session) -> Result<Option<AgentLaunchConfig>, String> {
    let Some(value) = session.task.labels.get(LAUNCH_RESUME_LABEL) else {
        return Ok(None);
    };
    if session.forked_from.is_none() {
        return Err(format!(
            "session {} carries a `{LAUNCH_RESUME_LABEL}` record but is not a session branch",
            session.id
        ));
    }
    if session.agent.acp_stdio_launch_command.is_some() {
        return Err(format!(
            "session {} is launched through an ACP adapter, which cannot resume the native \
             session its branch seeded",
            session.id
        ));
    }
    let record: BranchResume = serde_json::from_str(value).map_err(|error| {
        format!(
            "session {} has an unreadable `{LAUNCH_RESUME_LABEL}` record: {error}",
            session.id
        )
    })?;
    let agent_type = ah_core::AgentType::for_software(session.agent.agent.software);
    if let AgentRestoreSupport::Stateless { reason } = agent_restore_support(&agent_type) {
        return Err(format!(
            "session {} cannot resume its branch's native session: {reason}",
            session.id
        ));
    }
    let workspace = PathBuf::from(&session.workspace.mount_path);
    if !workspace.is_absolute() || !is_inside(&record.session_file_path, &workspace) {
        return Err(format!(
            "session {}'s seeded session file {} is not inside its workspace {}",
            session.id,
            record.session_file_path.display(),
            workspace.display()
        ));
    }
    if !record.session_file_path.is_file() {
        return Err(format!(
            "session {}'s seeded session file {} does not exist",
            session.id,
            record.session_file_path.display()
        ));
    }
    // The lexical check above does not see symlinks: the workspace is the
    // parent agent's tree, so a link in it (a session directory, or the file
    // itself) could name a file outside. Resolve both and check again.
    if !resolves_inside(&record.session_file_path, &workspace) {
        return Err(format!(
            "session {}'s seeded session file {} resolves outside its workspace {}",
            session.id,
            record.session_file_path.display(),
            workspace.display()
        ));
    }
    Ok(Some(AgentLaunchConfig::for_resumed_fork(
        agent_type,
        workspace,
        record.session_file_path,
        record.resume_identifier,
    )))
}

/// Whether `path` is a path strictly below `dir`, without `..` components.
fn is_inside(path: &Path, dir: &Path) -> bool {
    path.is_absolute()
        && path != dir
        && path.starts_with(dir)
        && !path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
}

/// Whether `path`, with every symlink resolved, is still strictly below `dir`
/// with its symlinks resolved.
fn resolves_inside(path: &Path, dir: &Path) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(dir)) {
        (Ok(path), Ok(dir)) => path != dir && path.starts_with(&dir),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        RuntimeConfig, RuntimeType, SessionForkPoint, SessionLinks, SessionStatus,
        SnapshotReference, TaskInfo, VcsInfo, WorkspaceInfo,
    };
    use std::collections::HashMap;

    fn branch_session(workspace: &Path, software: AgentSoftware) -> Session {
        let now = chrono::Utc::now();
        Session {
            cost: None,
            id: "child".to_string(),
            org_id: None,
            project_id: None,
            task: TaskInfo {
                prompt: "continue from the branch".to_string(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software,
                    version: "latest".to_string(),
                },
                model: "model".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: None,
                transport: None,
                snapshot_provider: "in_place".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: workspace.to_string_lossy().into_owned(),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: SessionStatus::Queued,
            created_at: now,
            updated_at: now,
            started_at: None,
            ended_at: None,
            parent_session_ids: vec!["parent".to_string()],
            continues_from: None,
            forked_from: Some(SessionForkPoint {
                parent_session_id: "parent".to_string(),
                moment_id: None,
                snapshot: SnapshotReference {
                    kind: "snapshot".to_string(),
                    id: "snapshot".to_string(),
                    content_id: "ah1s:snapshot".to_string(),
                },
                branch_id: None,
            }),
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: SessionLinks {
                self_link: "/api/v1/sessions/child".to_string(),
                events: "/api/v1/sessions/child/events".to_string(),
                logs: "/api/v1/sessions/child/logs".to_string(),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        }
    }

    fn with_record(mut session: Session, record: &BranchResume) -> Session {
        let (key, value) = record.to_label();
        session.task.labels.insert(key, value);
        session
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_branch_record_rebuilds_the_forkers_resume_launch() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().to_path_buf();
        let rollout = workspace.join(".codex/sessions/2026/10/18/rollout-x-thread.jsonl");
        std::fs::create_dir_all(rollout.parent().expect("parent")).expect("dirs");
        std::fs::write(&rollout, "{}\n").expect("rollout");
        let record = BranchResume {
            session_file_path: rollout.clone(),
            resume_identifier: Some("thread".to_string()),
        };
        let session = with_record(branch_session(&workspace, AgentSoftware::Codex), &record);

        let config = resume_launch_for(&session).expect("honoured").expect("a resume launch");

        assert_eq!(
            config,
            AgentLaunchConfig::for_resumed_fork(
                ah_core::AgentType::Codex,
                workspace.clone(),
                rollout,
                Some("thread".to_string()),
            )
        );
        assert_eq!(
            config.to_cli_args().unwrap()[..2],
            ["resume".to_string(), "thread".to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_session_without_a_record_launches_as_before() {
        let temp = tempfile::tempdir().expect("tempdir");
        let session = branch_session(temp.path(), AgentSoftware::Claude);
        assert_eq!(resume_launch_for(&session), Ok(None));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_record_that_cannot_be_honoured_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let inside = workspace.join(".claude/projects/forked-session.jsonl");
        std::fs::create_dir_all(inside.parent().expect("parent")).expect("dirs");
        std::fs::write(&inside, "{}\n").expect("session");
        let outside = temp.path().join("elsewhere.jsonl");
        std::fs::write(&outside, "{}\n").expect("session");
        let record = |path: &Path| BranchResume {
            session_file_path: path.to_path_buf(),
            resume_identifier: None,
        };

        let mut not_a_branch = with_record(
            branch_session(&workspace, AgentSoftware::Claude),
            &record(&inside),
        );
        not_a_branch.forked_from = None;
        let mut through_acp = with_record(
            branch_session(&workspace, AgentSoftware::Claude),
            &record(&inside),
        );
        through_acp.agent.acp_stdio_launch_command = Some(ah_domain_types::AcpLaunchCommand {
            binary: PathBuf::from("claude-code-acp"),
            args: Vec::new(),
        });
        let stateless = with_record(
            branch_session(&workspace, AgentSoftware::AntiGravity),
            &record(&inside),
        );
        let escaped = with_record(
            branch_session(&workspace, AgentSoftware::Claude),
            &record(&outside),
        );
        let traversal = with_record(
            branch_session(&workspace, AgentSoftware::Claude),
            &record(&workspace.join("../elsewhere.jsonl")),
        );
        let missing = with_record(
            branch_session(&workspace, AgentSoftware::Claude),
            &record(&workspace.join("gone.jsonl")),
        );
        let mut unreadable = branch_session(&workspace, AgentSoftware::Claude);
        unreadable.task.labels.insert(LAUNCH_RESUME_LABEL.to_string(), "{".to_string());

        for (name, session) in [
            ("not a branch", not_a_branch),
            ("through acp", through_acp),
            ("stateless agent", stateless),
            ("outside the workspace", escaped),
            ("parent traversal", traversal),
            ("missing file", missing),
            ("unreadable record", unreadable),
        ] {
            let outcome = resume_launch_for(&session);
            assert!(outcome.is_err(), "{name}: {outcome:?}");
        }
    }

    /// The workspace is the parent agent's tree, so a symlink in it could
    /// name a session file outside: the directory the session lives in, or
    /// the session file itself. Both are refused although the recorded path
    /// is lexically inside the workspace.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_record_that_escapes_through_a_symlink_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let outside_dir = temp.path().join("outside");
        std::fs::create_dir_all(workspace.join(".claude/projects")).expect("workspace");
        std::fs::create_dir_all(&outside_dir).expect("outside");
        let outside = outside_dir.join("elsewhere.jsonl");
        std::fs::write(&outside, "{}\n").expect("session");
        let record = |path: &Path| BranchResume {
            session_file_path: path.to_path_buf(),
            resume_identifier: None,
        };

        let linked_dir = workspace.join(".claude/linked-projects");
        std::os::unix::fs::symlink(&outside_dir, &linked_dir).expect("dir symlink");
        let linked_file = workspace.join(".claude/projects/linked-session.jsonl");
        std::os::unix::fs::symlink(&outside, &linked_file).expect("file symlink");

        for (name, path) in [
            ("symlinked directory", linked_dir.join("elsewhere.jsonl")),
            ("symlinked file", linked_file),
        ] {
            let session = with_record(
                branch_session(&workspace, AgentSoftware::Claude),
                &record(&path),
            );
            let outcome = resume_launch_for(&session);
            assert!(
                outcome.as_ref().is_err_and(|reason| reason.contains("resolves outside")),
                "{name}: {outcome:?}"
            );
        }

        // A symlinked workspace itself (e.g. macOS `/var` -> `/private/var`)
        // is fine: both sides resolve through it.
        let workspace_link = temp.path().join("workspace-link");
        std::os::unix::fs::symlink(&workspace, &workspace_link).expect("workspace symlink");
        let inside = workspace_link.join(".claude/projects/forked-session.jsonl");
        std::fs::write(&inside, "{}\n").expect("session");
        let session = with_record(
            branch_session(&workspace_link, AgentSoftware::Claude),
            &record(&inside),
        );
        assert!(matches!(resume_launch_for(&session), Ok(Some(_))));
    }
}
