// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session row of a **short-lived fork** of a session.
//!
//! A persistent agent answers a question from a fork of itself
//! (`specs/Persistent-Agents.md`, How a fork is made). The fork is its own
//! session: it has its own ID, its own proxy session, and its own cost, which
//! EP14 attributes to it and EP15 rolls up to the parent and its alias. So the
//! ledger records it as a row of its own, linked to the parent twice over:
//!
//! - `forked_from_session_id` names the session it is a fork of, the same
//!   column a timeline branch fills;
//! - `parent_session_ids` names it as spawned by the parent, through
//!   [`SpawnParentage`], so `ah session children` lists it.
//!
//! The fork-specific facts that have no column of their own (which mechanism
//! made it, the agent-native ID, the key the LLM proxy attributes its traffic
//! by) go into `runtime_config` under one `shortLivedFork` key.

use serde::{Deserialize, Serialize};

use crate::models::SessionRecord;
use crate::session_parentage::SpawnParentage;

/// The `runtime_config` key under which [`ShortLivedForkDetails`] is stored.
pub const SHORT_LIVED_FORK_RUNTIME_KEY: &str = "shortLivedFork";

/// What is recorded about a fork beyond its link to the parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortLivedForkDetails {
    /// The mechanism that made the fork (`ForkMechanism` in `ah-agents`,
    /// spelled as its stable name, e.g. `claude_resume_fork_session`).
    pub mechanism: String,
    /// The agent's own ID for the fork: a Claude Code session ID, a Codex
    /// thread ID, an ACP session ID.
    pub native_session_id: Option<String>,
    /// The key the LLM proxy attributes the fork's requests by: the fork's
    /// own proxy credential for a process fork, the Codex `thread_id` for a
    /// Codex in-process fork, the ACP session ID for an ACP in-process fork.
    pub proxy_session_key: Option<String>,
}

/// Build the session row for a short-lived fork of `parent`.
///
/// The fork inherits what makes it the same work in the same place (task,
/// project, repository, workspace, agent, runtime, working directory, role,
/// agent configuration) and none of the parent's lifecycle (status, PID,
/// multiplexer pane, end time, snapshots). It starts `running`; its owner
/// updates the status when the fork exits or is released.
pub fn short_lived_fork_record(
    parent: &SessionRecord,
    fork_session_id: impl Into<String>,
    started_at: impl Into<String>,
    details: &ShortLivedForkDetails,
) -> SessionRecord {
    let runtime_config = serde_json::json!({ SHORT_LIVED_FORK_RUNTIME_KEY: details });
    let mut record = SessionRecord {
        id: fork_session_id.into(),
        task_id: parent.task_id.clone(),
        role: parent.role.clone(),
        project_id: parent.project_id.clone(),
        repo_id: parent.repo_id,
        workspace_id: parent.workspace_id,
        agent_id: parent.agent_id,
        runtime_id: parent.runtime_id,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "running".to_string(),
        log_path: None,
        workspace_path: parent.workspace_path.clone(),
        started_at: started_at.into(),
        ended_at: None,
        agent_config: parent.agent_config.clone(),
        runtime_config: Some(runtime_config.to_string()),
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: Some(parent.id.clone()),
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
    };
    SpawnParentage::of_spawner(parent.id.clone()).record_on(&mut record);
    record
}

/// Read [`ShortLivedForkDetails`] back from a session row, or `None` when the
/// row is not a short-lived fork.
pub fn short_lived_fork_details(record: &SessionRecord) -> Option<ShortLivedForkDetails> {
    let runtime: serde_json::Value =
        serde_json::from_str(record.runtime_config.as_deref()?).ok()?;
    serde_json::from_value(runtime.get(SHORT_LIVED_FORK_RUNTIME_KEY)?.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, SessionStore, TenantContext};

    fn parent() -> SessionRecord {
        SessionRecord {
            id: "parent-session".to_string(),
            task_id: None,
            role: Some("coordinator".to_string()),
            project_id: Some("project-1".to_string()),
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: Some("tmux".to_string()),
            mux_session: Some("mux".to_string()),
            mux_window: Some(3),
            pane_left: None,
            pane_right: None,
            pid_agent: Some(4242),
            status: "running".to_string(),
            log_path: None,
            workspace_path: Some("/work/parent".to_string()),
            started_at: "2026-10-11T10:00:00Z".to_string(),
            ended_at: None,
            agent_config: Some(r#"{"agent":"claude"}"#.to_string()),
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
        }
    }

    /// The fork row links to its parent both ways and round-trips through the
    /// real (in-memory SQLite) session store.
    #[tokio::test]
    async fn a_short_lived_fork_is_its_own_session_linked_to_its_parent() {
        let db = Database::open_in_memory().await.expect("open db");
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        let parent = parent();
        store.insert(&parent).await.expect("insert parent");

        let details = ShortLivedForkDetails {
            mechanism: "claude_resume_fork_session".to_string(),
            native_session_id: Some("claude-fork-1".to_string()),
            proxy_session_key: Some("fork-credential".to_string()),
        };
        let fork =
            short_lived_fork_record(&parent, "fork-session", "2026-10-11T10:01:00Z", &details);
        store.insert(&fork).await.expect("insert fork");

        let read = store.get("fork-session").await.expect("get").expect("fork row");
        assert_eq!(
            read.forked_from_session_id.as_deref(),
            Some("parent-session")
        );
        assert_eq!(
            SpawnParentage::decode(read.parent_session_ids.as_deref()),
            SpawnParentage::of_spawner("parent-session")
        );
        assert_eq!(short_lived_fork_details(&read), Some(details));
        assert_eq!(read.workspace_path.as_deref(), Some("/work/parent"));
        assert_eq!(read.status, "running");
        // None of the parent's lifecycle is inherited.
        assert_eq!(read.pid_agent, None);
        assert_eq!(read.mux_session, None);
        assert_eq!(short_lived_fork_details(&parent), None);
    }
}
