// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;

use crate::host::EditorHost;

/// Generic `EditorHost::eval_json` selector for editor-specific test helpers.
///
/// Emacs and Neovim host adapters should route this selector to their real
/// test-mode side-panel state helper:
/// `agent-harbor-test-side-panel-state` for Emacs and
/// `require("agent-harbor.test").side_panel_state()` for Neovim.
pub const SIDE_PANEL_STATE_EXPR: &str = "agent-harbor.test.side_panel_state";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidePanel {
    pub header: HeaderRow,
    pub active_tasks: ActiveTasksSection,
    pub focused_task: FocusedTaskHeader,
    pub activity_timeline: ActivityTimeline,
    pub task_entry: TaskEntryView,
    pub reply_overlay: ReplyOverlay,
    pub notifications: Notifications,
    pub selected_task_id: Option<String>,
    pub selected_session_id: Option<String>,
    pub selected_branch_id: Option<String>,
    pub modified_files: Vec<String>,
    pub daemon_diff_modified_files: Vec<String>,
    pub raw: Value,
}

impl SidePanel {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        let raw = host
            .eval_json(SIDE_PANEL_STATE_EXPR)
            .await
            .context("reading Agent Harbor side-panel test state from editor host")?;
        Self::from_value(raw)
    }

    pub fn from_value(raw: Value) -> Result<Self> {
        let tasks = value_array(&raw, "tasks")?;
        let selected_task_id = string_field(&raw, "selectedTaskId");
        let selected_session_id = string_field(&raw, "selectedSessionId");
        let selected_branch_id = string_field(&raw, "selectedBranchId");
        let modified_files = string_vec_field(&raw, "modifiedFiles");
        let daemon_diff_modified_files = string_vec_field(&raw, "daemonDiffModifiedFiles");
        let header = HeaderRow::from_side_panel_state(&raw)?;
        let active_tasks = ActiveTasksSection::from_side_panel_state(&raw)?;
        let focused_task = FocusedTaskHeader::from_side_panel_state(&raw)?;
        let activity_timeline = ActivityTimeline::from_side_panel_state(&raw)?;
        let task_entry = TaskEntryView::from_side_panel_state(&raw)?;
        let reply_overlay = ReplyOverlay::from_side_panel_state(&raw)?;
        let notifications = Notifications::from_side_panel_state(&raw)?;

        if selected_task_id.is_some() {
            ensure!(
                tasks.iter().any(|task| string_field(task, "id") == selected_task_id),
                "selectedTaskId should match a rendered task row: state={raw}"
            );
        }

        Ok(Self {
            header,
            active_tasks,
            focused_task,
            activity_timeline,
            task_entry,
            reply_overlay,
            notifications,
            selected_task_id,
            selected_session_id,
            selected_branch_id,
            modified_files,
            daemon_diff_modified_files,
            raw,
        })
    }

    pub fn assert_selected_task(&self, task_id: &str) -> Result<()> {
        ensure!(
            self.selected_task_id.as_deref() == Some(task_id),
            "expected selected task {task_id}, got {:?}",
            self.selected_task_id
        );
        self.active_tasks.assert_contains_task(task_id)
    }

    pub fn assert_modified_file(&self, path: &str) -> Result<()> {
        ensure!(
            self.modified_files.iter().any(|file| file == path),
            "expected modified file {path}, got {:?}",
            self.modified_files
        );
        Ok(())
    }

    pub fn assert_daemon_diff_file(&self, path: &str) -> Result<()> {
        ensure!(
            self.daemon_diff_modified_files.iter().any(|file| file == path),
            "expected daemon diff file {path}, got {:?}",
            self.daemon_diff_modified_files
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRow {
    pub daemon_status: String,
    pub daemon_endpoint: Option<String>,
    pub daemon_error: Option<String>,
    pub new_task_button_visible: bool,
}

impl HeaderRow {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.header)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let daemon = raw
            .get("daemon")
            .filter(|value| value.is_object())
            .context("side-panel state field \"daemon\" should be an object")?;
        Ok(Self {
            daemon_status: string_field(daemon, "state").unwrap_or_else(|| "unknown".to_string()),
            daemon_endpoint: string_field(daemon, "endpoint"),
            daemon_error: string_field(daemon, "error"),
            new_task_button_visible: raw
                .get("header")
                .and_then(|header| bool_field(header, "newTaskButtonVisible"))
                .or_else(|| bool_field(raw, "newTaskButtonVisible"))
                .unwrap_or(false),
        })
    }

    pub fn assert_connected(&self) -> Result<()> {
        ensure!(
            self.daemon_status == "connected",
            "expected daemon to be connected, got {:?}",
            self
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTasksSection {
    pub folded: bool,
    pub task_rows: Vec<TaskRow>,
    pub filter: Option<String>,
    pub count: usize,
    pub dropdown_available: bool,
}

impl ActiveTasksSection {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.active_tasks)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let task_rows = value_array(raw, "tasks")?
            .iter()
            .map(TaskRow::from_value)
            .collect::<Result<Vec<_>>>()?;
        let active = raw.get("activeTasks").unwrap_or(&Value::Null);
        let count = active
            .get("count")
            .and_then(Value::as_u64)
            .map(|count| count as usize)
            .unwrap_or(task_rows.len());
        Ok(Self {
            folded: bool_field(raw, "accordionCollapsed").unwrap_or(false),
            dropdown_available: active
                .get("dropdownAvailable")
                .and_then(Value::as_bool)
                .unwrap_or(!task_rows.is_empty()),
            filter: string_field(active, "filter"),
            count,
            task_rows,
        })
    }

    pub fn task_by_id(&self, task_id: &str) -> Option<&TaskRow> {
        self.task_rows.iter().find(|row| row.id == task_id)
    }

    pub fn assert_contains_task(&self, task_id: &str) -> Result<()> {
        ensure!(
            self.task_by_id(task_id).is_some(),
            "expected active task row for {task_id}, got {:?}",
            self.task_rows
        );
        Ok(())
    }

    pub fn assert_count_matches_rows(&self) -> Result<()> {
        ensure!(
            self.count == self.task_rows.len(),
            "active task count {} did not match rows {}",
            self.count,
            self.task_rows.len()
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub id: String,
    pub status: Option<String>,
    pub title: Option<String>,
    pub session_ids: Vec<String>,
    pub branch_ids: Vec<String>,
    pub selected: bool,
}

impl TaskRow {
    fn from_value(value: &Value) -> Result<Self> {
        Ok(Self {
            id: string_field(value, "id").context("task row should include id")?,
            status: string_field(value, "status"),
            title: string_field(value, "title"),
            session_ids: string_vec_field(value, "sessionIds"),
            branch_ids: string_vec_field(value, "branchIds"),
            selected: bool_field(value, "selected").unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusedTaskHeader {
    pub title: Option<String>,
    pub status: Option<String>,
    pub task_id: Option<String>,
    pub agent_count: Option<usize>,
    pub stream_picker: StreamPicker,
    pub action_row: Vec<String>,
    pub branch_id: Option<String>,
}

impl FocusedTaskHeader {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.focused_task)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let focused = raw.get("focusedTask").unwrap_or(&Value::Null);
        let selected_session_id = string_field(raw, "selectedSessionId")
            .or_else(|| string_field(focused, "selectedSessionId"));
        let options = string_vec_field(focused, "streamOptions");
        Ok(Self {
            title: string_field(raw, "focusedTitle").or_else(|| string_field(focused, "title")),
            status: string_field(raw, "focusedStatus").or_else(|| string_field(focused, "status")),
            task_id: string_field(raw, "selectedTaskId")
                .or_else(|| string_field(focused, "taskId")),
            agent_count: focused
                .get("agentCount")
                .and_then(Value::as_u64)
                .map(|count| count as usize),
            stream_picker: StreamPicker {
                selected_session_id: selected_session_id.clone(),
                options: if options.is_empty() {
                    selected_session_id.into_iter().collect()
                } else {
                    options
                },
            },
            action_row: string_vec_field(focused, "actionRow"),
            branch_id: string_field(raw, "selectedBranchId")
                .or_else(|| string_field(focused, "branchId")),
        })
    }

    pub fn assert_task(&self, task_id: &str, title_snippet: &str) -> Result<()> {
        ensure!(
            self.task_id.as_deref() == Some(task_id),
            "focused task id mismatch: expected {task_id}, got {:?}",
            self.task_id
        );
        ensure!(
            self.title.as_deref().is_some_and(|title| title.contains(title_snippet)),
            "focused title should contain {title_snippet:?}, got {:?}",
            self.title
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPicker {
    pub selected_session_id: Option<String>,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityTimeline {
    pub cards: Vec<ActivityCard>,
    pub event_count: usize,
    pub auto_follow: bool,
    pub search_query: Option<String>,
}

impl ActivityTimeline {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.activity_timeline)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let timeline = raw.get("timeline").unwrap_or(&Value::Null);
        let cards = value_array(raw, "timelineCards")?
            .iter()
            .map(ActivityCard::from_value)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            event_count: raw
                .get("timelineEventCount")
                .and_then(Value::as_u64)
                .map(|count| count as usize)
                .unwrap_or(cards.len()),
            auto_follow: bool_field(timeline, "autoFollow").unwrap_or(true),
            search_query: string_field(timeline, "searchQuery"),
            cards,
        })
    }

    pub async fn wait_for_card(
        host: &mut dyn EditorHost,
        text_snippet: &str,
        timeout: Duration,
    ) -> Result<ActivityCard> {
        let deadline = Instant::now() + timeout;
        loop {
            let timeline = Self::parse(host).await?;
            if let Some(card) = timeline.cards.into_iter().find(|card| {
                card.summary.contains(text_snippet) || card.expanded_body.contains(text_snippet)
            }) {
                return Ok(card);
            }
            if Instant::now() >= deadline {
                bail!("timed out waiting for activity card containing {text_snippet:?}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn expand_card(host: &mut dyn EditorHost, card_id: &str) -> Result<()> {
        host.execute(&format!("agent-harbor.timeline.expand-card {card_id}")).await
    }

    pub async fn toggle_auto_follow(host: &mut dyn EditorHost) -> Result<()> {
        host.execute("agent-harbor.timeline.toggle-auto-follow").await
    }

    pub async fn search(host: &mut dyn EditorHost, query: &str) -> Result<()> {
        host.execute(&format!("agent-harbor.timeline.search {query}")).await
    }

    pub fn assert_card_sequence(&self, snippets: &[&str]) -> Result<()> {
        let mut next_index = 0usize;
        for snippet in snippets {
            let found = self
                .cards
                .iter()
                .enumerate()
                .skip(next_index)
                .find(|(_, card)| {
                    card.summary.contains(snippet) || card.expanded_body.contains(snippet)
                })
                .map(|(index, _)| index);
            match found {
                Some(index) => next_index = index + 1,
                None => {
                    // Dump the timeline so a failure under parallel-load is
                    // diagnosable from CI logs rather than requiring a local
                    // repro (the assertion otherwise hides the actual card
                    // order behind a one-line error and the test is a
                    // hour-long compile to reproduce).
                    let summary = self
                        .cards
                        .iter()
                        .enumerate()
                        .map(|(i, card)| {
                            let body_snip = card
                                .expanded_body
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(80)
                                .collect::<String>();
                            let summary_snip =
                                card.summary.chars().take(80).collect::<String>();
                            format!(
                                "  [{i:3}] session={:?} kind={:?} type={:?} summary={summary_snip:?} body={body_snip:?}",
                                card.session_id, card.kind, card.event_type
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    bail!(
                        "missing timeline snippet {snippet:?} after card index {next_index}\n\
                         timeline cards ({} total):\n{summary}",
                        self.cards.len(),
                    );
                }
            }
        }
        Ok(())
    }

    pub fn session_ids(&self) -> HashSet<&str> {
        self.cards.iter().filter_map(|card| card.session_id.as_deref()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityCard {
    pub id: String,
    pub kind: ActivityCardKind,
    pub event_type: String,
    pub session_id: Option<String>,
    pub summary: String,
    pub expanded_body: String,
    pub timestamp: Option<String>,
}

impl ActivityCard {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Self::parse_all(host)
            .await?
            .into_iter()
            .next()
            .context("side panel did not contain any activity cards")
    }

    pub async fn parse_all(host: &mut dyn EditorHost) -> Result<Vec<Self>> {
        Ok(SidePanel::parse(host).await?.activity_timeline.cards)
    }

    fn from_value(value: &Value) -> Result<Self> {
        let event_type = string_field(value, "eventType")
            .or_else(|| string_field(value, "type"))
            .unwrap_or_else(|| "event".to_string());
        let summary = string_field(value, "text")
            .or_else(|| string_field(value, "summary"))
            .unwrap_or_default();
        Ok(Self {
            id: string_field(value, "id").unwrap_or_else(|| {
                format!(
                    "{}:{}:{}",
                    string_field(value, "sessionId").unwrap_or_default(),
                    timestamp_string(value).unwrap_or_default(),
                    event_type
                )
            }),
            kind: ActivityCardKind::from_event_type(&event_type),
            event_type,
            session_id: string_field(value, "sessionId"),
            timestamp: timestamp_string(value),
            expanded_body: string_field(value, "body")
                .or_else(|| string_field(value, "expandedBody"))
                .unwrap_or_else(|| summary.clone()),
            summary,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActivityCardKind {
    Status,
    Thought,
    Ran,
    ToolResult,
    Edited,
    Read,
    User,
    Completed,
    Log,
    Error,
    Orchestration,
    Delegation,
    SubAgent,
    Other(String),
}

impl ActivityCardKind {
    pub fn from_event_type(event_type: &str) -> Self {
        match event_type {
            "status" => Self::Status,
            "thought" => Self::Thought,
            "tool_use" | "ran" => Self::Ran,
            "tool_result" => Self::ToolResult,
            "file_edit" | "diff" | "edited" => Self::Edited,
            "file_read" | "read" => Self::Read,
            "user_input" | "user" => Self::User,
            "turn_complete" | "completed" => Self::Completed,
            "log" => Self::Log,
            "error" => Self::Error,
            "orchestration" => Self::Orchestration,
            "delegation" => Self::Delegation,
            "sub_agent" => Self::SubAgent,
            other => Self::Other(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntryView {
    pub visible: bool,
    pub fields: HashMap<String, Value>,
    pub last_error: Option<String>,
    pub last_response: Option<Value>,
    pub submitting: bool,
}

impl TaskEntryView {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.task_entry)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let task_entry = raw.get("taskEntry").unwrap_or(&Value::Null);
        let fields = task_entry
            .get("fields")
            .and_then(Value::as_object)
            .map(|fields| fields.iter().map(|(key, value)| (key.clone(), value.clone())).collect())
            .unwrap_or_default();
        Ok(Self {
            visible: bool_field(task_entry, "visible").unwrap_or(false),
            fields,
            last_error: string_field(task_entry, "lastError"),
            last_response: task_entry.get("lastResponse").filter(|value| !value.is_null()).cloned(),
            submitting: bool_field(task_entry, "submitting").unwrap_or(false),
        })
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields
            .get(name)
            .or_else(|| self.fields.get(&name.replace('-', "_")))
            .or_else(|| self.fields.get(&name.replace('_', "-")))
    }

    pub fn field_string(&self, name: &str) -> Option<String> {
        self.field(name).and_then(|value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        })
    }

    pub async fn submit(host: &mut dyn EditorHost) -> Result<()> {
        host.execute("agent-harbor.task-entry.submit").await
    }

    pub async fn save_draft(host: &mut dyn EditorHost) -> Result<()> {
        host.execute("agent-harbor.task-entry.save-draft").await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyOverlay {
    pub visible: bool,
    pub popup_visible: bool,
    pub task_id: Option<String>,
    pub feedback_id: Option<String>,
    pub text: String,
    pub voice_enabled: bool,
    pub last_error: Option<String>,
    pub last_response: Option<Value>,
}

impl ReplyOverlay {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.reply_overlay)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let reply = raw.get("replyOverlay").unwrap_or(&Value::Null);
        Ok(Self {
            visible: bool_field(reply, "visible")
                .unwrap_or_else(|| reply.as_object().is_some_and(|object| !object.is_empty())),
            popup_visible: bool_field(reply, "popupVisible").unwrap_or(false),
            task_id: string_field(reply, "taskId"),
            feedback_id: string_field(reply, "feedbackId"),
            text: string_field(reply, "text").unwrap_or_default(),
            voice_enabled: bool_field(reply, "voiceEnabled").unwrap_or(false),
            last_error: string_field(reply, "lastError"),
            last_response: reply.get("lastResponse").filter(|value| !value.is_null()).cloned(),
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub async fn type_text(host: &mut dyn EditorHost, text: &str) -> Result<()> {
        host.keys(text).await
    }

    pub async fn submit(host: &mut dyn EditorHost) -> Result<()> {
        host.execute("agent-harbor.reply.submit").await
    }

    pub async fn toggle_voice(host: &mut dyn EditorHost) -> Result<()> {
        host.execute("agent-harbor.reply.toggle-voice").await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notifications {
    pub channel_routing_indicator: Option<String>,
    pub banner_text: Option<String>,
    pub pending_feedback_task_ids: Vec<String>,
    pub quick_action_ids: Vec<String>,
    pub reply_rows: usize,
}

impl Notifications {
    pub async fn parse(host: &mut dyn EditorHost) -> Result<Self> {
        Ok(SidePanel::parse(host).await?.notifications)
    }

    fn from_side_panel_state(raw: &Value) -> Result<Self> {
        let notifications = raw.get("notifications").unwrap_or(&Value::Null);
        let banner = raw.get("feedbackBanner").unwrap_or(&Value::Null);
        let daemon = raw.get("daemon").unwrap_or(&Value::Null);
        let banner_text = string_field(notifications, "bannerText")
            .or_else(|| string_field(banner, "question"))
            .or_else(|| string_field(daemon, "error"));
        Ok(Self {
            channel_routing_indicator: string_field(notifications, "channelRoutingIndicator")
                .or_else(|| string_field(notifications, "channel")),
            banner_text,
            pending_feedback_task_ids: string_vec_field(raw, "pendingFeedbackTaskIds"),
            quick_action_ids: string_vec_field(raw, "quickActionIds"),
            reply_rows: raw.get("replyRows").and_then(Value::as_u64).unwrap_or(0) as usize,
        })
    }
}

fn value_array<'a>(value: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    value
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("side-panel state field {field:?} should be an array: {value}"))
}

fn string_field(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(|field| match field {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    })
}

fn bool_field(value: &Value, field: &str) -> Option<bool> {
    value.get(field).and_then(|value| match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) if text == "false" || text == ":false" => Some(false),
        Value::String(text) if text == "true" || text == "t" => Some(true),
        _ => None,
    })
}

fn string_vec_field(value: &Value, field: &str) -> Vec<String> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(ToOwned::to_owned)).collect())
        .unwrap_or_default()
}

fn timestamp_string(value: &Value) -> Option<String> {
    value.get("timestamp").and_then(|timestamp| match timestamp {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
}
