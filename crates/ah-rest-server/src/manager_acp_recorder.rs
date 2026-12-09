// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production [`ManagerSessionRecorder`] of the long-lived ACP host
//! (`specs/Manager-Agent.md` § The seed, "The long-lived ACP agent host"):
//! the Manager session and its forks recorded over the server's session
//! store, so they are ordinary sessions in the session list, the TUI viewer
//! and the WebUI (operator decision, 2026-11-16).
//!
//! - **The Manager session** is opened before its agent is launched
//!   ([`StoreRecorder::open_manager_session`]): `ah agent start
//!   --session-id` reads its row and does not create it. It is labelled
//!   [`FEED_ROLE`], the role of the sessions a baseline is started and fed
//!   in: its feed turns end like any turn, and the label is what keeps them
//!   out of the inbox (`crate::inbox`, `is_feed_session`), so the scheduler
//!   never evaluates the Manager's own baseline.
//! - **Each fork** is a sub-session of it ([`ManagerSessionRecorder::open_fork`]),
//!   labelled [`EVALUATION_ROLE`] like a fresh spawn's session, so the inbox
//!   and the scheduler treat its ended turn as an evaluation's, and a restart
//!   finds it among the leftovers (`FreshSpawnHost::leftover_sessions`). Its
//!   events are projected into the Manager session as `SubAgent` events.
//! - **Every timestamp** is on the scheduler's clock
//!   (`state.cache_warmth.clock()`), as the evaluation's own reads are.

use std::collections::HashMap;

use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::manager_acp_host::{AcpTurn, ManagerSessionRecorder};
use crate::manager_session::{EVALUATION_ROLE, FEED_ROLE, MANAGER_ROLE_LABEL};
use crate::models::InternalSession;
use crate::state::AppState;

/// The park request a recorded turn ends with: the wait the inbox reads as
/// an ended turn ([`crate::inbox::WaitFold`]).
const TURN_END_REQUEST: &str = "turn";

/// Records the Manager session and its forks in the server's session store.
pub struct StoreRecorder {
    state: AppState,
    /// The Manager's fixed directory, where its agent runs in place: every
    /// session's workspace mount path.
    workdir: String,
    /// The Manager's agent, as every session's row names it.
    agent: AgentChoice,
}

impl StoreRecorder {
    /// A recorder over `state`'s session store for the Manager running
    /// `agent` in `workdir`.
    pub fn new(state: AppState, workdir: String, agent: AgentChoice) -> Self {
        Self {
            state,
            workdir,
            agent,
        }
    }

    /// The agent entry of a Manager launched as `ah agent start --agent acp
    /// --acp-agent-cmd <acp_command>`, on `model` (`None`: the agent's own).
    pub fn acp_agent(acp_command: &str, model: Option<String>) -> anyhow::Result<AgentChoice> {
        let command = AcpLaunchCommand::from_command_string(acp_command)
            .map_err(|error| anyhow::anyhow!("invalid manager.acp-command: {error}"))?;
        Ok(AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "latest".to_string(),
            },
            model: model.unwrap_or_default(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: Some(command),
            tier: None,
        })
    }

    /// Create the Manager session's row, id `session` (picked by the
    /// starter), `Running` and labelled [`FEED_ROLE`]. Called before the
    /// agent is launched, which reads the row.
    pub async fn open_manager_session(&self, session: &str) -> anyhow::Result<()> {
        self.insert(
            session,
            FEED_ROLE,
            None,
            "The Manager's baseline".to_string(),
        )
        .await
    }

    /// Insert a `Running` session row `id` with the Manager `role`, a child
    /// of `parent` when there is one. The role is stored on the task launch
    /// parameters as well: a row read back from the database takes its labels
    /// from them (`record_to_internal_session`), and the inbox and the
    /// restart's leftover scan read the role there.
    async fn insert(
        &self,
        id: &str,
        role: &str,
        parent: Option<&str>,
        prompt: String,
    ) -> anyhow::Result<()> {
        let now = self.state.cache_warmth.clock().now();
        let labels = HashMap::from([(MANAGER_ROLE_LABEL.to_string(), role.to_string())]);
        let launch_params = ah_local_db::TaskLaunchParamsRecord {
            id: 0,
            session_id: id.to_string(),
            prompt: prompt.clone(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: None,
            labels: Some(serde_json::to_string(&labels)?),
            browser_automation: 0,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        };
        let session = InternalSession {
            created_from_request: false,
            session: Session {
                id: id.to_string(),
                // The Manager serves the default organization
                // (`FreshSpawnHost::tenant`).
                org_id: Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
                project_id: None,
                // A session the manager has just spawned has no usage yet.
                cost: None,
                task: TaskInfo {
                    prompt,
                    attachments: HashMap::new(),
                    labels,
                },
                agent: self.agent.clone(),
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
                    mount_path: self.workdir.clone(),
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
                allowed_tools: None,
                status: SessionStatus::Running,
                created_at: now,
                updated_at: now,
                started_at: Some(now),
                ended_at: None,
                parent_session_ids: parent.map(str::to_string).into_iter().collect(),
                continues_from: None,
                // A fork point names a filesystem snapshot; an ACP fork has
                // none, as the Manager's directory is not snapshotted.
                forked_from: None,
                agentharborfs_branch_id: None,
                base_snapshot: None,
                starting_point_selection: None,
                starting_point_fallback_reason: None,
                head_snapshot: None,
                activity: Default::default(),
                priority: Default::default(),
                origin_front_end: Default::default(),
                description: None,
                handle: None,
                withheld: Vec::new(),
                manager: None,
                links: SessionLinks {
                    self_link: format!("/api/v1/sessions/{id}"),
                    events: format!("/api/v1/sessions/{id}/events"),
                    logs: format!("/api/v1/sessions/{id}/logs"),
                },
            },
            output: None,
            logs: Vec::new(),
            events: Vec::new(),
            observed_timeline: None,
            fleet_assignment: None,
            extensions_request: None,
            manager_request: None,
            provisioned_workspace_cleanup: None,
            completion_criteria: None,
        };
        self.state
            .session_store
            .insert_session_for_team(session, None, Some(launch_params), None)
            .await
    }

    /// End `session` with the terminal `status`: the status event, then the
    /// row, as a recorder publishes a terminal status
    /// ([`SessionStore::publish_recorder_terminal_status`] expects its event
    /// persisted already). A session that has ended already keeps its end.
    async fn end(&self, session: &str, status: SessionStatus) -> anyhow::Result<()> {
        anyhow::ensure!(status.is_terminal(), "{status:?} does not end a session");
        let store = &self.state.session_store;
        let current = store
            .get_session(session)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown session {session}"))?;
        if current.session.status.is_terminal() {
            return Ok(());
        }
        store
            .add_session_event(session, SessionEvent::status(status.clone(), self.now_ms()))
            .await?;
        store.publish_recorder_terminal_status(session, status).await
    }
}

/// The log line a reply's text is recorded as. The reply reader
/// ([`crate::conversation_dispatch::reply_text`]) skips a streamed line that
/// starts with `[` (a bridge's bracketed notice) and reads a
/// `[session-file:agent] ` line as one whole message, so a reply that starts
/// with `[` (a JSON array, a link) is recorded in that form to be read at all.
fn reply_line(text: &str) -> String {
    if text.starts_with('[') {
        format!("[session-file:agent] {text}")
    } else {
        text.to_string()
    }
}

#[async_trait]
impl ManagerSessionRecorder for StoreRecorder {
    async fn open_manager(&self, session: &str) -> anyhow::Result<()> {
        self.open_manager_session(session).await
    }

    /// ☐ The relation `fork` is not recorded: a live session's row has no
    /// parent relation yet, only its parents (M14,
    /// `milestones/2026-10-14-Inbox-Prioritization.milestones.org`, "A live
    /// sub-session carries its relation").
    async fn open_fork(&self, manager_session: &str, fork: &str) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let prompt = format!("Manager evaluation (ACP fork {fork})");
        self.insert(&id, EVALUATION_ROLE, Some(manager_session), prompt).await?;
        // Its events become `SubAgent` events of the Manager session.
        if let Err(error) =
            self.state.session_store.register_parent_session(&id, manager_session).await
        {
            // Not left running with no one to end it: the host gets the
            // error and never learns the id.
            self.close(&id, SessionStatus::Failed).await;
            return Err(error.context("could not make the fork a sub-session of the Manager's"));
        }
        Ok(id)
    }

    async fn record_prompt(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        let event = SessionEvent::user_input(prompt.to_string(), "text", None, None, self.now_ms());
        self.state.session_store.add_session_event(session, event).await
    }

    /// The turn's tool calls and their results, in order, converted as the
    /// server's ACP bridge converts any agent's (`crate::acp_bridge`), then
    /// the reply's text as one line, and the turn's end. The reply's chunks
    /// are not recorded one by one, and no other update is: a
    /// `session_complete` would end the fork's session, which only
    /// [`Self::close`] does.
    async fn record_turn(&self, session: &str, turn: &AcpTurn) -> anyhow::Result<()> {
        let store = &self.state.session_store;
        let ts = self.now_ms();
        for update in turn.updates.iter().filter(|update| is_tool_update(update)) {
            if let Some(event) =
                crate::acp_bridge::AcpBridge::session_update_to_event_at(session, update, ts)
            {
                store.add_session_event(session, event).await?;
            }
        }
        if !turn.text.trim().is_empty() {
            let line = SessionEvent::log(SessionLogLevel::Info, reply_line(&turn.text), None, ts);
            store.add_session_event(session, line).await?;
        }
        // The timeline's turn end; ACP reports no token counts with it.
        if let Some(reason) = &turn.stop_reason {
            store
                .add_session_event(session, SessionEvent::turn_complete(reason, 0, 0, ts))
                .await?;
        }
        // The park the inbox and `turn_of` read as the reply's end.
        store
            .add_session_event(
                session,
                SessionEvent::session_awaiting_input(TURN_END_REQUEST, ts),
            )
            .await
    }

    async fn close(&self, session: &str, status: SessionStatus) {
        if let Err(error) = self.end(session, status).await {
            tracing::warn!(session, "could not end a Manager session: {error:#}");
        }
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.state.session_store.get_session_events(session).await
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        Ok(self
            .state
            .session_store
            .get_session(session)
            .await?
            .map(|session| session.session.status))
    }

    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.state.session_store.subscribe_session_events(session).await
    }

    fn now_ms(&self) -> u64 {
        let now = self.state.cache_warmth.clock().now();
        u64::try_from(now.timestamp_millis()).unwrap_or_default()
    }
}

/// Whether `update` is an ACP tool call or tool call update
/// (<https://agentclientprotocol.com/protocol/tool-calls>), the kinds the
/// recorder keeps.
fn is_tool_update(update: &serde_json::Value) -> bool {
    matches!(
        update.get("sessionUpdate").and_then(serde_json::Value::as_str),
        Some("tool_call" | "tool_call_start" | "tool_call_update" | "tool_call_end")
    )
}

#[cfg(test)]
mod tests {
    //! Run against the server's real session store (`DatabaseSessionStore`
    //! over an in-memory SQLite database, built by
    //! `DefaultServerDependencies`): no double is used.

    use super::*;
    use crate::config::ServerConfig;
    use crate::dependencies::DefaultServerDependencies;

    /// A recorder over a fresh server's store, and a new Manager session id
    /// (new per test, in case the in-memory database is shared).
    async fn recorder() -> (StoreRecorder, String) {
        let deps = DefaultServerDependencies::new(ServerConfig::default()).await;
        let state = deps.expect("deps").into_state();
        let agent = StoreRecorder::acp_agent("claude-code-acp", None).expect("agent");
        let recorder = StoreRecorder::new(state, "/tmp/ah-manager".to_string(), agent);
        (recorder, uuid::Uuid::new_v4().to_string())
    }

    /// The Manager session is a `Running` row labelled as a baseline's own,
    /// on the ACP agent, before its agent is launched.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn open_manager_session_creates_a_running_labelled_row() {
        let (recorder, manager) = recorder().await;
        recorder.open_manager_session(&manager).await.expect("open");
        let row = recorder.state.session_store.get_session(&manager).await.unwrap().expect("row");
        assert_eq!(row.session.status, SessionStatus::Running);
        assert_eq!(
            row.session.task.labels.get(MANAGER_ROLE_LABEL).map(String::as_str),
            Some(FEED_ROLE)
        );
        assert_eq!(row.session.agent.agent.software, AgentSoftware::Acp);
        assert_eq!(row.session.workspace.mount_path, "/tmp/ah-manager");
    }

    /// A fork is an evaluation sub-session of the Manager session, and its
    /// events are projected into the Manager session.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn open_fork_creates_a_child_of_the_manager_session() {
        let (recorder, manager) = recorder().await;
        recorder.open_manager_session(&manager).await.expect("open");
        let fork = recorder.open_fork(&manager, "acp-fork-1").await.expect("fork");
        let row = recorder.state.session_store.get_session(&fork).await.unwrap().expect("row");
        assert_eq!(row.session.parent_session_ids, vec![manager.clone()]);
        assert_eq!(
            row.session.task.labels.get(MANAGER_ROLE_LABEL).map(String::as_str),
            Some(EVALUATION_ROLE)
        );
        recorder.record_prompt(&fork, "evaluate").await.expect("prompt");
        let parent = recorder.events(&manager).await.expect("events");
        assert!(parent.iter().any(|event| matches!(event, SessionEvent::SubAgent(_))));
    }

    /// A recorded prompt and turn leave the session waiting on an ended
    /// turn, whose reply is the turn's text, even one starting with `[`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_recorded_turn_is_an_ended_turn() {
        let (recorder, manager) = recorder().await;
        recorder.open_manager_session(&manager).await.expect("open");
        let fork = recorder.open_fork(&manager, "acp-fork-1").await.expect("fork");
        recorder.record_prompt(&fork, "evaluate").await.expect("prompt");
        let turn = AcpTurn {
            text: "[1, 2]".to_string(),
            stop_reason: Some("end_turn".to_string()),
            updates: Vec::new(),
        };
        recorder.record_turn(&fork, &turn).await.expect("turn");
        let events = recorder.events(&fork).await.expect("events");
        let fold = crate::inbox::WaitFold::of(&events);
        let waiting = fold.waiting().expect("waiting");
        assert_eq!(waiting.kind, ah_inbox::InboxItemKind::EndedTurn);
        assert_eq!(crate::conversation_dispatch::reply_text(&events), "[1, 2]");
    }

    /// A turn's tool call and its result are recorded before the reply, and
    /// neither its message chunks nor a `session_complete` are: the reply is
    /// still the turn's text and the session still waits on its ended turn.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_turns_tool_calls_are_recorded() {
        let (recorder, manager) = recorder().await;
        recorder.open_manager_session(&manager).await.expect("open");
        let fork = recorder.open_fork(&manager, "acp-fork-1").await.expect("fork");
        recorder.record_prompt(&fork, "evaluate").await.expect("prompt");
        let turn = AcpTurn {
            text: "continue".to_string(),
            stop_reason: Some("end_turn".to_string()),
            updates: vec![
                serde_json::json!({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "contin"}}),
                serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "call-1",
                    "title": "Read", "status": "pending", "rawInput": {"path": "journal.md"}}),
                serde_json::json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1",
                    "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": "JOURNAL"}}]}),
                serde_json::json!({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ue"}}),
                serde_json::json!({"sessionUpdate": "session_complete"}),
            ],
        };
        recorder.record_turn(&fork, &turn).await.expect("turn");
        let events = recorder.events(&fork).await.expect("events");
        let tool_use = events
            .iter()
            .position(|event| matches!(event, SessionEvent::ToolUse(_)))
            .expect("the tool call");
        let tool_result = events
            .iter()
            .position(|event| matches!(event, SessionEvent::ToolResult(_)))
            .expect("its result");
        assert!(tool_use < tool_result);
        assert!(!events.iter().any(|event| matches!(
            event,
            SessionEvent::Status(status) if status.status == SessionStatus::Completed
        )));
        assert_eq!(
            crate::conversation_dispatch::reply_text(&events),
            "continue"
        );
        let fold = crate::inbox::WaitFold::of(&events);
        assert_eq!(
            fold.waiting().expect("waiting").kind,
            ah_inbox::InboxItemKind::EndedTurn
        );
    }

    /// Closing a session stores its terminal status, and a second close
    /// keeps the first end.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn close_sets_a_terminal_status() {
        let (recorder, manager) = recorder().await;
        recorder.open_manager_session(&manager).await.expect("open");
        recorder.close(&manager, SessionStatus::Completed).await;
        assert_eq!(
            recorder.status(&manager).await.unwrap(),
            Some(SessionStatus::Completed)
        );
        recorder.close(&manager, SessionStatus::Failed).await;
        assert_eq!(
            recorder.status(&manager).await.unwrap(),
            Some(SessionStatus::Completed)
        );
    }
}
