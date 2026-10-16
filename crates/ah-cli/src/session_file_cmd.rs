// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local path-based inspection and conversion for native agent session files.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agents::session_watchers::{
    AntiGravitySessionWatcher, ClaudeCodeSessionWatcher, CodexSessionWatcher,
    CopilotSessionWatcher, GeminiSessionWatcher, GooseSessionWatcher, GrokSessionWatcher,
    OpenCodeSessionWatcher, QwenSessionWatcher, SessionFileEvent, SessionFileWatcher,
    create_watcher_for_path, infer_agent_type_from_path,
};
use ah_agents::{
    AntiGravitySessionWriter, ClaudeCodeSessionWriter, CodexSessionWriter, GeminiSessionWriter,
    GooseSessionWriter, GrokSessionWriter, OpenCodeSessionWriter, QwenSessionWriter,
};
use ah_core::{
    AgentSessionWriter, AgentType, FileModificationType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionFileContent, SessionMetadata, ToolResult,
};
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_FILE_MODIFICATION, EVENT_TAG_SESSION_INFO,
    EVENT_TAG_SUB_AGENT_END, EVENT_TAG_SUB_AGENT_START, EVENT_TAG_TERMINAL_COMMAND,
    EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE, RecAgentEvent,
};
use ah_recorder::{AhrEvent, AhrReader, AhrWriter, Record, WriterConfig};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionToolStatus, WorkspaceStatus};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

use crate::rest_cli::{print_json, write_stdout, write_stdout_line};

const SESSION_FILE_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_DISCOVERY_FILES: usize = 20_000;

#[derive(Debug, Args)]
pub struct SessionFileArgs {
    #[command(subcommand)]
    pub command: SessionFileCommands,
}

#[derive(Debug, Subcommand)]
pub enum SessionFileCommands {
    /// List native agent session files under a path.
    List(SessionFileListArgs),
    /// Inspect one native agent session file.
    Inspect(SessionFileInspectArgs),
    /// Convert native session files between supported agent formats.
    Convert(SessionFileConvertArgs),
    /// Inspect an Agent Harbor AHR recording file.
    #[command(name = "inspect-ahr")]
    InspectAhr(SessionFileInspectAhrArgs),
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileListArgs {
    /// File or directory to inspect. Directories are searched recursively.
    pub path: PathBuf,
    /// Restrict discovery to one native agent format.
    #[arg(long = "agent", value_enum)]
    pub agent: Option<SessionFileAgent>,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileInspectArgs {
    /// Native agent session file to inspect.
    pub path: PathBuf,
    /// Source native agent format. Defaults to path-based detection.
    #[arg(long = "agent", value_enum)]
    pub agent: Option<SessionFileAgent>,
    /// Print parsed events instead of a summary.
    #[arg(long)]
    pub events: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileConvertArgs {
    /// Source native agent session file, or a directory containing session files.
    pub input: PathBuf,
    /// Source native agent format. Defaults to path-based detection.
    #[arg(long = "from", value_enum)]
    pub from: Option<SessionFileAgent>,
    /// Target native agent format.
    #[arg(long = "to", value_enum)]
    pub to: SessionFileAgent,
    /// Output file path for one input, or output directory for many inputs.
    #[arg(long)]
    pub output: PathBuf,
    /// Include events before this zero-based boundary. Defaults to all events.
    #[arg(long = "up-to-event-index")]
    pub up_to_event_index: Option<usize>,
    /// Append this user message to the converted session file.
    #[arg(long = "message")]
    pub message: Option<String>,
    /// Agent version string to write when the target format carries one.
    #[arg(long = "target-version")]
    pub target_version: Option<String>,
    /// Replace existing output files.
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileInspectAhrArgs {
    /// AHR recording file to inspect.
    pub path: PathBuf,
    /// Print every decoded AHR event as JSONL.
    #[arg(long)]
    pub events: bool,
    /// Print every raw AHR record as metadata-only JSONL.
    #[arg(long = "raw-records", conflicts_with = "events")]
    pub raw_records: bool,
    /// Maximum number of events to print with --events.
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionFileAgent {
    ClaudeCode,
    Codex,
    Goose,
    Opencode,
    Grok,
    Gemini,
    Qwen,
    Copilot,
    AntiGravity,
}

#[derive(Debug, Clone, Serialize)]
struct DiscoveredSessionFile {
    path: PathBuf,
    agent: SessionFileAgent,
}

#[derive(Debug, Clone, Serialize)]
struct NativeSessionSummary {
    path: PathBuf,
    agent: SessionFileAgent,
    session_id: String,
    cwd: PathBuf,
    event_count: usize,
    parsed_event_count: usize,
    entry_type_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeSessionConvertResult {
    pub input: PathBuf,
    pub output: PathBuf,
    pub from: SessionFileAgent,
    pub to: SessionFileAgent,
    pub input_events: usize,
    pub output_bytes: usize,
    pub output_mime_type: &'static str,
    pub checksum: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeSessionImportResult {
    pub input: PathBuf,
    pub output: PathBuf,
    pub from: SessionFileAgent,
    pub output_events: usize,
    pub output_bytes: u64,
    pub output_mime_type: &'static str,
    pub checksum: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AhrEventJson {
    Data {
        index: usize,
        timestamp_ns: u64,
        byte_offset: u64,
        data: String,
    },
    Snapshot {
        index: usize,
        timestamp_ns: u64,
        label: Option<String>,
    },
    Resize {
        index: usize,
        timestamp_ns: u64,
        cols: u16,
        rows: u16,
    },
    AgentEvent {
        index: usize,
        timestamp_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AhrRawRecordJson {
    Data {
        index: usize,
        timestamp_ns: u64,
        byte_offset: u64,
        byte_len: usize,
    },
    Resize {
        index: usize,
        timestamp_ns: u64,
        cols: u16,
        rows: u16,
    },
    Input {
        index: usize,
        timestamp_ns: u64,
        byte_len: usize,
    },
    Mark {
        index: usize,
        timestamp_ns: u64,
        code: u32,
        value: u32,
    },
    Snapshot {
        index: usize,
        timestamp_ns: u64,
        snapshot_id: u64,
        anchor_byte: u64,
        expected_event_index: Option<u32>,
        observed_event_index: u32,
        label: Option<String>,
    },
    AgentEvent {
        index: usize,
        timestamp_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload_bytes: usize,
    },
    SnapshotManifest {
        index: usize,
        timestamp_ns: u64,
        json_bytes: usize,
    },
    SnapshotBlob {
        index: usize,
        timestamp_ns: u64,
        algorithm: String,
        hash: String,
        compressed: bool,
        compressed_size: u64,
        uncompressed_size: u64,
    },
    SnapshotIndex {
        index: usize,
        timestamp_ns: u64,
        entries: usize,
    },
}

#[derive(Debug, Clone, Serialize)]
struct AhrSummary {
    path: PathBuf,
    event_count: usize,
    raw_record_count: usize,
    data_events: usize,
    resize_events: usize,
    snapshot_events: usize,
    agent_events: usize,
    total_data_bytes: usize,
    raw_data_bytes: usize,
    raw_input_bytes: usize,
    raw_record_type_counts: BTreeMap<String, usize>,
    first_timestamp_ns: Option<u64>,
    last_timestamp_ns: Option<u64>,
}

struct NativeSessionRead {
    path: PathBuf,
    source_agent: SessionFileAgent,
    events: Vec<SessionFileEvent>,
    timeline: ObservedEventTimeline,
}

struct ConvertNativeSessionOptions<'a> {
    source_agent: Option<SessionFileAgent>,
    target_agent: SessionFileAgent,
    up_to_event_index: Option<usize>,
    message: Option<&'a str>,
    target_version: Option<&'a str>,
    overwrite: bool,
}

impl SessionFileArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        match self.command {
            SessionFileCommands::List(args) => args.run(json).await,
            SessionFileCommands::Inspect(args) => args.run(json).await,
            SessionFileCommands::Convert(args) => args.run(json).await,
            SessionFileCommands::InspectAhr(args) => args.run(json).await,
        }
    }
}

impl SessionFileListArgs {
    async fn run(self, json: bool) -> Result<()> {
        let discovered = discover_session_files(&self.path, self.agent)?;
        if json {
            print_json(&discovered)
        } else {
            for item in discovered {
                write_stdout_line(format!("{}\t{}", item.agent.as_str(), item.path.display()))?;
            }
            Ok(())
        }
    }
}

impl SessionFileInspectArgs {
    async fn run(self, json: bool) -> Result<()> {
        let session = read_native_session(&self.path, self.agent).await?;
        if self.events {
            if json {
                print_json(&session.events)
            } else {
                for event in session.events {
                    write_stdout_line(serde_json::to_string(&event)?)?;
                }
                Ok(())
            }
        } else {
            let summary = native_session_summary(&session);
            if json {
                print_json(&summary)
            } else {
                write_stdout(format_native_session_summary(&summary))
            }
        }
    }
}

impl SessionFileConvertArgs {
    async fn run(self, json: bool) -> Result<()> {
        let inputs = discover_inputs_for_conversion(&self.input, self.from)?;
        if inputs.is_empty() {
            bail!(
                "no supported native session files found under {}",
                self.input.display()
            );
        }
        let output_is_dir = self.output.exists() && self.output.is_dir();
        if inputs.len() > 1 && !output_is_dir {
            bail!(
                "converting {} session files requires --output to name an existing directory",
                inputs.len()
            );
        }

        let mut results = Vec::with_capacity(inputs.len());
        for input in inputs {
            let output = if output_is_dir {
                self.output.join(default_output_filename(&input, self.to))
            } else {
                self.output.clone()
            };
            let result = convert_native_session_file(
                &input,
                &output,
                ConvertNativeSessionOptions {
                    source_agent: self.from,
                    target_agent: self.to,
                    up_to_event_index: self.up_to_event_index,
                    message: self.message.as_deref(),
                    target_version: self.target_version.as_deref(),
                    overwrite: self.overwrite,
                },
            )
            .await?;
            results.push(result);
        }

        if json {
            print_json(&results)
        } else {
            for result in results {
                write_stdout_line(format!(
                    "{} -> {} ({}, {} bytes)",
                    result.input.display(),
                    result.output.display(),
                    result.to.as_str(),
                    result.output_bytes
                ))?;
            }
            Ok(())
        }
    }
}

impl SessionFileInspectAhrArgs {
    async fn run(self, json: bool) -> Result<()> {
        if self.raw_records {
            let records = read_ahr_records(&self.path)?;
            let iter = records.iter().enumerate().take(self.limit.unwrap_or(usize::MAX));
            if json {
                let values = iter.map(ahr_raw_record_json).collect::<Vec<_>>();
                print_json(&values)
            } else {
                for value in iter.map(ahr_raw_record_json) {
                    write_stdout_line(serde_json::to_string(&value)?)?;
                }
                Ok(())
            }
        } else if self.events {
            let events = read_ahr_events(&self.path)?;
            let iter = events.iter().enumerate().take(self.limit.unwrap_or(usize::MAX));
            if json {
                let values = iter.map(ahr_event_json).collect::<Vec<_>>();
                print_json(&values)
            } else {
                for value in iter.map(ahr_event_json) {
                    write_stdout_line(serde_json::to_string(&value)?)?;
                }
                Ok(())
            }
        } else {
            let events = read_ahr_events(&self.path)?;
            let records = read_ahr_records(&self.path)?;
            let summary = summarize_ahr_file(&self.path, &events, &records);
            if json {
                print_json(&summary)
            } else {
                write_stdout(format_ahr_summary(&summary))
            }
        }
    }
}

async fn convert_native_session_file(
    input: &Path,
    output: &Path,
    options: ConvertNativeSessionOptions<'_>,
) -> Result<NativeSessionConvertResult> {
    let session = read_native_session(input, options.source_agent).await?;
    let mut timeline = session.timeline.clone();
    timeline.agent_type = options.target_agent.to_agent_type();
    let writer = writer_for_agent(options.target_agent, options.target_version)?;
    let boundary = options.up_to_event_index.unwrap_or(timeline.len());
    let mut content = writer.generate_session_file(&timeline, boundary, &timeline.session)?;
    if let Some(message) = options.message {
        writer.inject_message(&mut content, message)?;
    }
    write_session_content(output, &content, options.overwrite)?;
    Ok(NativeSessionConvertResult {
        input: session.path,
        output: output.to_path_buf(),
        from: session.source_agent,
        to: options.target_agent,
        input_events: session.events.len(),
        output_bytes: content.bytes.len(),
        output_mime_type: content.mime_type,
        checksum: content.checksum,
    })
}

pub async fn export_ahr_to_native_session_file(
    input: &Path,
    format: &str,
    output: Option<&Path>,
) -> Result<NativeSessionConvertResult> {
    let target_agent = SessionFileAgent::from_export_format(format)?;
    let output = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_ahr_export_output_filename(input, target_agent));
    let events = read_ahr_events(input)?;
    let timeline = ahr_events_to_timeline(input, target_agent.to_agent_type(), &events)?;
    if timeline.is_empty() {
        let raw_record_count = read_ahr_records(input)?.len();
        if raw_record_count > 0 {
            bail!(
                "{} contains {} raw AHR records but no native-agent timeline events; inspect it with `ah session-file inspect-ahr {}` or `ah session-file inspect-ahr --raw-records {}` instead of exporting it as a {} session file",
                input.display(),
                raw_record_count,
                input.display(),
                input.display(),
                target_agent.as_str()
            );
        }
    }
    let writer = writer_for_agent(target_agent, None)?;
    let content = writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;
    write_session_content(&output, &content, false)?;
    Ok(NativeSessionConvertResult {
        input: input.to_path_buf(),
        output,
        from: target_agent,
        to: target_agent,
        input_events: timeline.len(),
        output_bytes: content.bytes.len(),
        output_mime_type: content.mime_type,
        checksum: content.checksum,
    })
}

pub async fn import_native_session_file_to_ahr(
    input: &Path,
    source_agent: Option<SessionFileAgent>,
    output: Option<&Path>,
) -> Result<NativeSessionImportResult> {
    let session = read_native_session(input, source_agent).await?;
    let output = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_native_import_output_filename(input));
    if output.exists() {
        bail!(
            "refusing to overwrite existing AHR output {}; choose a different --output path",
            output.display()
        );
    }

    let output_events = write_timeline_to_ahr(&session.timeline, &output)?;
    let output_bytes = std::fs::metadata(&output)
        .with_context(|| format!("failed to stat imported AHR {}", output.display()))?
        .len();
    let output_content = std::fs::read(&output)
        .with_context(|| format!("failed to read imported AHR {}", output.display()))?;
    Ok(NativeSessionImportResult {
        input: session.path,
        output,
        from: session.source_agent,
        output_events,
        output_bytes,
        output_mime_type: "application/vnd.agent-harbor.ahr",
        checksum: SessionFileContent::compute_checksum(&output_content),
    })
}

fn default_ahr_export_output_filename(input: &Path, target_agent: SessionFileAgent) -> PathBuf {
    let file_name = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("session");
    input.with_file_name(format!("{file_name}.{}", target_agent.default_extension()))
}

fn default_native_import_output_filename(input: &Path) -> PathBuf {
    let file_name = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("session");
    input.with_file_name(format!("{file_name}.ahr"))
}

fn write_timeline_to_ahr(timeline: &ObservedEventTimeline, output: &Path) -> Result<usize> {
    let mut writer = AhrWriter::create(output, WriterConfig::default())
        .with_context(|| format!("failed to create imported AHR {}", output.display()))?;
    let mut event_idx: u32 = 0;

    if !timeline
        .events
        .iter()
        .any(|event| matches!(event.kind, ObservedEventKind::SessionInfo { .. }))
    {
        let session_info = ObservedEventKind::SessionInfo {
            session_id: timeline.session.session_id.clone(),
            cwd: timeline.session.cwd.to_string_lossy().to_string(),
            metadata: serde_json::json!({
                "model": timeline.session.model,
                "provider": timeline.session.provider,
            }),
        };
        append_observed_kind_to_ahr(
            &mut writer,
            event_idx,
            datetime_to_ns(Utc::now()),
            &session_info,
        )?;
        event_idx += 1;
    }

    for event in &timeline.events {
        append_observed_kind_to_ahr(
            &mut writer,
            event_idx,
            datetime_to_ns(event.started_at),
            &event.kind,
        )?;
        event_idx += 1;
    }
    drop(writer);
    Ok(event_idx as usize)
}

fn append_observed_kind_to_ahr(
    writer: &mut AhrWriter,
    event_idx: u32,
    timestamp_ns: u64,
    kind: &ObservedEventKind,
) -> Result<()> {
    writer
        .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
            timestamp_ns,
            event_idx,
            event_kind_tag(kind),
            serde_json::to_vec(kind).context("serialize observed event for AHR import")?,
        )))
        .context("append observed event to imported AHR")
}

fn event_kind_tag(kind: &ObservedEventKind) -> u8 {
    match kind {
        ObservedEventKind::ToolExecution { .. } => EVENT_TAG_TOOL_EXECUTION,
        ObservedEventKind::FileModification { .. } => EVENT_TAG_FILE_MODIFICATION,
        ObservedEventKind::TerminalCommand { .. } => EVENT_TAG_TERMINAL_COMMAND,
        ObservedEventKind::AgentMessage { .. } | ObservedEventKind::LlmRequest { .. } => {
            EVENT_TAG_AGENT_MESSAGE
        }
        ObservedEventKind::UserMessage { .. } => EVENT_TAG_USER_MESSAGE,
        ObservedEventKind::SessionInfo { .. } => EVENT_TAG_SESSION_INFO,
        ObservedEventKind::SubAgentStart { .. } => EVENT_TAG_SUB_AGENT_START,
        ObservedEventKind::SubAgentEnd { .. } => EVENT_TAG_SUB_AGENT_END,
    }
}

fn default_ahr_session_id(path: &Path) -> String {
    if path.file_name().and_then(|name| name.to_str()) == Some("events.ahr") {
        if let Some(parent_name) = path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
        {
            if !parent_name.is_empty() {
                return parent_name.to_string();
            }
        }
    }
    default_session_id(path)
}

fn ahr_events_to_timeline(
    path: &Path,
    target_agent_type: AgentType,
    events: &[AhrEvent],
) -> Result<ObservedEventTimeline> {
    let mut metadata = SessionMetadata::new(default_ahr_session_id(path), std::env::current_dir()?);
    let mut kinds = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let AhrEvent::AgentEvent {
            ts_ns,
            event_idx,
            event_kind_tag,
            payload,
        } = event
        else {
            continue;
        };
        let Some(kind) = ahr_agent_event_payload_to_observed_kind(*event_kind_tag, payload)? else {
            continue;
        };
        if let ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata: agent_metadata,
        } = &kind
        {
            if !session_id.is_empty() {
                metadata.session_id = session_id.clone();
            }
            if !cwd.is_empty() {
                metadata.cwd = PathBuf::from(cwd);
            }
            if let Some(model) = agent_metadata.get("model").and_then(|value| value.as_str()) {
                metadata.model = Some(model.to_string());
            }
            if let Some(provider) = agent_metadata.get("provider").and_then(|value| value.as_str())
            {
                metadata.provider = Some(provider.to_string());
            }
        }
        kinds.push((
            format!("ahr-{event_idx}-{index}"),
            kind,
            ns_to_datetime(*ts_ns),
            *event_idx as u64,
        ));
    }
    let mut timeline = ObservedEventTimeline::new(target_agent_type, metadata);
    for (event_id, kind, detected_at, pty_byte_offset) in kinds {
        timeline.push_event(ObservedEvent::with_timestamps(
            event_id,
            kind,
            detected_at,
            None,
            pty_byte_offset,
        ));
    }
    Ok(timeline)
}

fn ahr_agent_event_payload_to_observed_kind(
    event_kind_tag: u8,
    payload: &[u8],
) -> Result<Option<ObservedEventKind>> {
    if let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) {
        return Ok(rest_session_event_to_observed_kind(event));
    }
    if let Ok(kind) = serde_json::from_slice::<ObservedEventKind>(payload) {
        return Ok(Some(kind));
    }
    if let Ok(text) = std::str::from_utf8(payload) {
        if !text.trim().is_empty() {
            return Ok(Some(ObservedEventKind::AgentMessage {
                content: text.to_string(),
                is_thinking: false,
            }));
        }
    }
    bail!(
        "AHR agent event tag {} has a payload that is neither REST SessionEvent JSON nor ObservedEventKind JSON",
        event_kind_tag
    )
}

fn rest_session_event_to_observed_kind(event: SessionEvent) -> Option<ObservedEventKind> {
    match event {
        SessionEvent::UserInput(input) => Some(ObservedEventKind::UserMessage {
            content: bytes_to_string(input.content),
        }),
        SessionEvent::Thought(thought) => Some(ObservedEventKind::AgentMessage {
            content: bytes_to_string(thought.thought),
            is_thinking: true,
        }),
        SessionEvent::Log(log) => {
            let level = match log.level {
                SessionLogLevel::Debug => "debug",
                SessionLogLevel::Info => "info",
                SessionLogLevel::Warn => "warn",
                SessionLogLevel::Error => "error",
            };
            Some(ObservedEventKind::AgentMessage {
                content: format!("[{level}] {}", bytes_to_string(log.message)),
                is_thinking: false,
            })
        }
        SessionEvent::Error(error) => Some(ObservedEventKind::AgentMessage {
            content: format!("[error] {}", bytes_to_string(error.message)),
            is_thinking: false,
        }),
        SessionEvent::Plan(plan) => Some(ObservedEventKind::AgentMessage {
            content: serde_json::to_string(&plan).unwrap_or_else(|_| "plan updated".to_string()),
            is_thinking: true,
        }),
        SessionEvent::ToolUse(tool) => Some(ObservedEventKind::ToolExecution {
            tool_name: bytes_to_string(tool.tool_name),
            args: parse_json_bytes_or_string(tool.tool_args),
            result: ToolResult::success(""),
            duration_ms: 0,
        }),
        SessionEvent::ToolResult(tool) => Some(ObservedEventKind::ToolExecution {
            tool_name: bytes_to_string(tool.tool_name),
            args: serde_json::json!({
                "tool_execution_id": bytes_to_string(tool.tool_execution_id)
            }),
            result: if matches!(tool.status, SessionToolStatus::Failed) {
                ToolResult::error(bytes_to_string(tool.tool_output))
            } else {
                ToolResult::success(bytes_to_string(tool.tool_output))
            },
            duration_ms: 0,
        }),
        SessionEvent::FileEdit(edit) => Some(ObservedEventKind::FileModification {
            path: PathBuf::from(bytes_to_string(edit.file_path)),
            modification_type: FileModificationType::Modified,
            bytes_changed: edit.lines_added.saturating_add(edit.lines_removed) as u64,
        }),
        SessionEvent::FileRead(read) => Some(ObservedEventKind::TerminalCommand {
            command: "read_file".to_string(),
            args: vec![bytes_to_string(read.file_path)],
            exit_code: Some(0),
            stdout_bytes: 0,
            stderr_bytes: 0,
        }),
        SessionEvent::Workspace(workspace) => {
            if workspace.status == WorkspaceStatus::Ready {
                let cwd = workspace.mount_path.map(bytes_to_string).unwrap_or_default();
                Some(ObservedEventKind::SessionInfo {
                    session_id: String::new(),
                    cwd,
                    metadata: serde_json::json!({
                        "working_copy_mode": workspace.working_copy_mode.map(bytes_to_string),
                        "provider": workspace.provider.map(bytes_to_string),
                    }),
                })
            } else {
                None
            }
        }
        SessionEvent::Status(_)
        | SessionEvent::TurnComplete(_)
        | SessionEvent::Diff(_)
        | SessionEvent::SubAgent(_)
        | SessionEvent::Delegation(_)
        | SessionEvent::Orchestration(_)
        | SessionEvent::LlmRequest(_)
        | SessionEvent::ContextFiles(_)
        | SessionEvent::FleetFence(_)
        | SessionEvent::FleetHost(_)
        | SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::ProxyCredentialRotated(_)
        | SessionEvent::ProxyRateLimitAbsorbed(_)
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::LinkSpans(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_) => None,
    }
}

fn bytes_to_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into())
}

fn parse_json_bytes_or_string(bytes: Vec<u8>) -> serde_json::Value {
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| serde_json::Value::String(bytes_to_string(bytes)))
}

fn ns_to_datetime(ts_ns: u64) -> DateTime<Utc> {
    let secs = (ts_ns / 1_000_000_000).min(i64::MAX as u64) as i64;
    let nanos = (ts_ns % 1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nanos).unwrap_or_else(Utc::now)
}

fn datetime_to_ns(timestamp: DateTime<Utc>) -> u64 {
    timestamp.timestamp_nanos_opt().unwrap_or_default() as u64
}

async fn read_native_session(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<NativeSessionRead> {
    if !path.exists() {
        bail!("session file does not exist: {}", path.display());
    }
    if path.is_dir() {
        bail!(
            "expected one native session file, got directory {}; use `ah session-file list` first",
            path.display()
        );
    }

    let (mut watcher, source_agent) = create_watcher(path, source_agent).await?;
    let mut rx = watcher
        .start(false)
        .await
        .with_context(|| format!("failed to start session-file parser for {}", path.display()))?;
    let mut events = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(SESSION_FILE_DRAIN_TIMEOUT, rx.recv()).await {
        events.push(event);
    }
    watcher.stop().await.ok();

    let timeline = events_to_timeline(path, source_agent, &events)?;
    Ok(NativeSessionRead {
        path: path.to_path_buf(),
        source_agent,
        events,
        timeline,
    })
}

async fn create_watcher(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<(Box<dyn SessionFileWatcher>, SessionFileAgent)> {
    if let Some(agent) = source_agent {
        let watcher: Box<dyn SessionFileWatcher> = match agent {
            SessionFileAgent::ClaudeCode => {
                Box::new(ClaudeCodeSessionWatcher::new(path.to_path_buf()))
            }
            SessionFileAgent::Codex => Box::new(CodexSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Goose => Box::new(GooseSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Opencode => Box::new(OpenCodeSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Grok => Box::new(GrokSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Gemini => Box::new(GeminiSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Qwen => Box::new(QwenSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Copilot => Box::new(CopilotSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::AntiGravity => {
                Box::new(AntiGravitySessionWatcher::new(path.to_path_buf()))
            }
        };
        return Ok((watcher, agent));
    }

    let (watcher, agent_type) = create_watcher_for_path(path).await.with_context(|| {
        format!(
            "could not infer native session format for {}",
            path.display()
        )
    })?;
    let agent = SessionFileAgent::from_agent_type(&agent_type).ok_or_else(|| {
        anyhow::anyhow!(
            "unsupported native session format for {}: {}",
            path.display(),
            agent_type.display_name()
        )
    })?;
    Ok((watcher, agent))
}

fn events_to_timeline(
    path: &Path,
    source_agent: SessionFileAgent,
    events: &[SessionFileEvent],
) -> Result<ObservedEventTimeline> {
    let mut metadata = SessionMetadata::new(default_session_id(path), std::env::current_dir()?);
    for event in events {
        if let Some(ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata: agent_metadata,
        }) = event.entry_type.to_observed_event_kind()
        {
            if !session_id.is_empty() {
                metadata.session_id = session_id;
            }
            if !cwd.is_empty() {
                metadata.cwd = PathBuf::from(cwd);
            }
            if let Some(model) = agent_metadata.get("model").and_then(|value| value.as_str()) {
                metadata.model = Some(model.to_string());
            }
            if let Some(provider) = agent_metadata.get("provider").and_then(|value| value.as_str())
            {
                metadata.provider = Some(provider.to_string());
            }
        }
    }

    let mut timeline = ObservedEventTimeline::new(source_agent.to_agent_type(), metadata);
    for event in events {
        let Some(kind) = event.entry_type.to_observed_event_kind() else {
            continue;
        };
        timeline.push_event(ObservedEvent::with_timestamps(
            event.event_id.clone(),
            kind,
            event.detected_at,
            None,
            event.file_offset,
        ));
    }
    Ok(timeline)
}

fn discover_inputs_for_conversion(
    input: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<Vec<PathBuf>> {
    if input.is_file() {
        return Ok(vec![input.to_path_buf()]);
    }
    Ok(discover_session_files(input, source_agent)?
        .into_iter()
        .map(|item| item.path)
        .collect())
}

fn discover_session_files(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<Vec<DiscoveredSessionFile>> {
    let mut discovered = Vec::new();
    if path.is_file() {
        if let Some(agent) = source_agent
            .or_else(|| SessionFileAgent::from_agent_type(&infer_agent_type_from_path(path)))
        {
            discovered.push(DiscoveredSessionFile {
                path: path.to_path_buf(),
                agent,
            });
        }
        return Ok(discovered);
    }
    if !path.is_dir() {
        bail!("path is neither file nor directory: {}", path.display());
    }

    let mut stack = vec![path.to_path_buf()];
    let mut visited_files = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("failed to read directory {}", dir.display()))?
        {
            let entry = entry?;
            let entry_path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if should_skip_discovery_dir(&entry_path) {
                    continue;
                }
                stack.push(entry_path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            visited_files += 1;
            if visited_files > MAX_DISCOVERY_FILES {
                bail!(
                    "session-file discovery under {} examined more than {} files; narrow the path",
                    path.display(),
                    MAX_DISCOVERY_FILES
                );
            }
            let agent = source_agent
                .filter(|agent| looks_like_session_file_for_agent(&entry_path, *agent))
                .or_else(|| {
                    SessionFileAgent::from_agent_type(&infer_agent_type_from_path(&entry_path))
                });
            if let Some(agent) = agent {
                discovered.push(DiscoveredSessionFile {
                    path: entry_path,
                    agent,
                });
            }
        }
    }
    discovered.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(discovered)
}

fn should_skip_discovery_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".git" | "target" | "node_modules" | ".direnv" | ".venv")
    )
}

fn looks_like_session_file_for_agent(path: &Path, agent: SessionFileAgent) -> bool {
    let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    match agent {
        SessionFileAgent::ClaudeCode | SessionFileAgent::Goose => extension == "jsonl",
        SessionFileAgent::Codex => file_name.ends_with(".rollout.jsonl"),
        SessionFileAgent::Opencode => {
            file_name == "opencode-stable.db" || extension == "json" || extension == "db"
        }
        SessionFileAgent::Grok => file_name == "chat_history.jsonl",
        SessionFileAgent::Gemini => file_name.starts_with("session-") && extension == "jsonl",
        // Qwen names its session file `<sessionId>.jsonl` (a UUID); accept any
        // `.jsonl` under a qwen chats dir. See QwenSessionWriter STEP-0 notes.
        SessionFileAgent::Qwen => extension == "jsonl",
        SessionFileAgent::Copilot => file_name == "events.jsonl",
        SessionFileAgent::AntiGravity => file_name == "transcript.jsonl",
    }
}

fn writer_for_agent(
    agent: SessionFileAgent,
    target_version: Option<&str>,
) -> Result<Box<dyn AgentSessionWriter>> {
    let writer: Box<dyn AgentSessionWriter> = match agent {
        SessionFileAgent::ClaudeCode => Box::new(ClaudeCodeSessionWriter::new(
            target_version.unwrap_or("1.0.0").to_string(),
        )),
        SessionFileAgent::Codex => Box::new(CodexSessionWriter::new(
            target_version.unwrap_or("0.1.0").to_string(),
        )),
        SessionFileAgent::Goose => Box::new(GooseSessionWriter::new()),
        SessionFileAgent::Opencode => Box::new(OpenCodeSessionWriter::new()),
        SessionFileAgent::Grok => Box::new(GrokSessionWriter::new()),
        SessionFileAgent::Gemini => Box::new(GeminiSessionWriter::new()),
        SessionFileAgent::Qwen => Box::new(QwenSessionWriter::new()),
        SessionFileAgent::Copilot => {
            bail!(
                "Copilot events.jsonl is a read-only native format; converting or exporting to Copilot is not supported"
            )
        }
        SessionFileAgent::AntiGravity => Box::new(AntiGravitySessionWriter::new()),
    };
    Ok(writer)
}

fn write_session_content(
    output: &Path,
    content: &SessionFileContent,
    overwrite: bool,
) -> Result<()> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory {}", parent.display()))?;
    }
    if output.exists() && !overwrite {
        bail!(
            "output already exists: {} (pass --overwrite to replace)",
            output.display()
        );
    }
    std::fs::write(output, &content.bytes).with_context(|| {
        format!(
            "failed to write converted session file {}",
            output.display()
        )
    })
}

fn native_session_summary(session: &NativeSessionRead) -> NativeSessionSummary {
    let mut entry_type_counts = BTreeMap::new();
    for event in &session.events {
        *entry_type_counts
            .entry(entry_type_name(&event.entry_type).to_string())
            .or_insert(0) += 1;
    }
    NativeSessionSummary {
        path: session.path.clone(),
        agent: session.source_agent,
        session_id: session.timeline.session.session_id.clone(),
        cwd: session.timeline.session.cwd.clone(),
        event_count: session.events.len(),
        parsed_event_count: session.timeline.events.len(),
        entry_type_counts,
    }
}

fn entry_type_name(entry: &ah_agents::session_watchers::SessionEntryType) -> &'static str {
    use ah_agents::session_watchers::SessionEntryType;
    match entry {
        SessionEntryType::AgentMessage {
            is_thinking: true, ..
        } => "thinking",
        SessionEntryType::AgentMessage { .. } => "agent_message",
        SessionEntryType::UserMessage { .. } => "user_message",
        SessionEntryType::ToolUse { .. } => "tool_use",
        SessionEntryType::ToolResult { .. } => "tool_result",
        SessionEntryType::SessionHeader { .. } => "session_header",
        SessionEntryType::Unknown { .. } => "unknown",
    }
}

fn format_native_session_summary(summary: &NativeSessionSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!("Path:          {}\n", summary.path.display()));
    out.push_str(&format!("Agent:         {}\n", summary.agent.as_str()));
    out.push_str(&format!("Session ID:    {}\n", summary.session_id));
    out.push_str(&format!("CWD:           {}\n", summary.cwd.display()));
    out.push_str(&format!("Events:        {}\n", summary.event_count));
    out.push_str(&format!("Parsed events: {}\n", summary.parsed_event_count));
    if !summary.entry_type_counts.is_empty() {
        out.push_str("Entry types:\n");
        for (name, count) in &summary.entry_type_counts {
            out.push_str(&format!("  {name}: {count}\n"));
        }
    }
    out
}

fn default_session_id(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("session")
        .to_string()
}

fn default_output_filename(input: &Path, target_agent: SessionFileAgent) -> String {
    let stem = input.file_stem().and_then(|stem| stem.to_str()).unwrap_or("session");
    format!("{stem}.{}", target_agent.default_extension())
}

fn read_ahr_events(path: &Path) -> Result<Vec<AhrEvent>> {
    reject_json_recording_file(path)?;
    let mut reader = AhrReader::new(path)
        .with_context(|| format!("failed to open AHR recording {}", path.display()))?;
    reader
        .read_all_events()
        .with_context(|| format!("failed to read AHR recording {}", path.display()))
}

fn read_ahr_records(path: &Path) -> Result<Vec<Record>> {
    reject_json_recording_file(path)?;
    let mut reader = AhrReader::new(path)
        .with_context(|| format!("failed to open AHR recording {}", path.display()))?;
    reader
        .read_all_records()
        .with_context(|| format!("failed to read raw AHR records from {}", path.display()))
}

fn reject_json_recording_file(path: &Path) -> Result<()> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return Ok(()),
    };
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).unwrap_or(0);
    let first = buf[..n].iter().copied().find(|b| !b.is_ascii_whitespace());
    if matches!(first, Some(b'{' | b'[')) {
        bail!(
            "{} looks like JSON, not a binary AHR recording. `ah session recording --json` downloads REST recording JSON; use a local events.ahr file with `ah session-file inspect-ahr` or `ah session export`.",
            path.display()
        );
    }
    Ok(())
}

fn ahr_event_json((index, event): (usize, &AhrEvent)) -> AhrEventJson {
    match event {
        AhrEvent::Data {
            ts_ns,
            start_byte_off,
            data,
        } => AhrEventJson::Data {
            index,
            timestamp_ns: *ts_ns,
            byte_offset: *start_byte_off,
            data: String::from_utf8_lossy(data).to_string(),
        },
        AhrEvent::Snapshot(snapshot) => AhrEventJson::Snapshot {
            index,
            timestamp_ns: snapshot.ts_ns,
            label: snapshot.label.clone(),
        },
        AhrEvent::Resize { ts_ns, cols, rows } => AhrEventJson::Resize {
            index,
            timestamp_ns: *ts_ns,
            cols: *cols,
            rows: *rows,
        },
        AhrEvent::AgentEvent {
            ts_ns,
            event_idx,
            event_kind_tag,
            payload,
        } => AhrEventJson::AgentEvent {
            index,
            timestamp_ns: *ts_ns,
            event_idx: *event_idx,
            event_kind_tag: *event_kind_tag,
            payload: String::from_utf8_lossy(payload).to_string(),
        },
    }
}

fn ahr_raw_record_json((index, record): (usize, &Record)) -> AhrRawRecordJson {
    match record {
        Record::Data(record) => AhrRawRecordJson::Data {
            index,
            timestamp_ns: record.header.ts_ns,
            byte_offset: record.start_byte_off,
            byte_len: record.bytes.len(),
        },
        Record::Resize(record) => AhrRawRecordJson::Resize {
            index,
            timestamp_ns: record.header.ts_ns,
            cols: record.cols,
            rows: record.rows,
        },
        Record::Input(record) => AhrRawRecordJson::Input {
            index,
            timestamp_ns: record.header.ts_ns,
            byte_len: record.bytes.len(),
        },
        Record::Mark(record) => AhrRawRecordJson::Mark {
            index,
            timestamp_ns: record.header.ts_ns,
            code: record.code,
            value: record.val,
        },
        Record::Snapshot(record) => AhrRawRecordJson::Snapshot {
            index,
            timestamp_ns: record.header.ts_ns,
            snapshot_id: record.snapshot_id,
            anchor_byte: record.anchor_byte,
            expected_event_index: record.expected_event_index(),
            observed_event_index: record.observed_event_idx,
            label: (!record.label.is_empty()).then(|| record.label.clone()),
        },
        Record::AgentEvent(record) => AhrRawRecordJson::AgentEvent {
            index,
            timestamp_ns: record.header.ts_ns,
            event_idx: record.event_idx,
            event_kind_tag: record.event_kind_tag,
            payload_bytes: record.payload.len(),
        },
        Record::SnapshotManifest(record) => AhrRawRecordJson::SnapshotManifest {
            index,
            timestamp_ns: record.header.ts_ns,
            json_bytes: record.json.len(),
        },
        Record::SnapshotBlob(record) => AhrRawRecordJson::SnapshotBlob {
            index,
            timestamp_ns: record.header.ts_ns,
            algorithm: record.algorithm.clone(),
            hash: record.hash.clone(),
            compressed: record.compressed,
            compressed_size: record.compressed_size,
            uncompressed_size: record.uncompressed_size,
        },
        Record::SnapshotIndex(record) => AhrRawRecordJson::SnapshotIndex {
            index,
            timestamp_ns: record.header.ts_ns,
            entries: record.entries.len(),
        },
    }
}

fn ahr_raw_record_type(record: &Record) -> &'static str {
    match record {
        Record::Data(_) => "data",
        Record::Resize(_) => "resize",
        Record::Input(_) => "input",
        Record::Mark(_) => "mark",
        Record::Snapshot(_) => "snapshot",
        Record::AgentEvent(_) => "agent_event",
        Record::SnapshotManifest(_) => "snapshot_manifest",
        Record::SnapshotBlob(_) => "snapshot_blob",
        Record::SnapshotIndex(_) => "snapshot_index",
    }
}

fn summarize_ahr_file(path: &Path, events: &[AhrEvent], records: &[Record]) -> AhrSummary {
    let mut summary = AhrSummary {
        path: path.to_path_buf(),
        event_count: events.len(),
        raw_record_count: records.len(),
        data_events: 0,
        resize_events: 0,
        snapshot_events: 0,
        agent_events: 0,
        total_data_bytes: 0,
        raw_data_bytes: 0,
        raw_input_bytes: 0,
        raw_record_type_counts: BTreeMap::new(),
        first_timestamp_ns: None,
        last_timestamp_ns: None,
    };
    for record in records {
        *summary
            .raw_record_type_counts
            .entry(ahr_raw_record_type(record).to_string())
            .or_insert(0) += 1;
        match record {
            Record::Data(record) => summary.raw_data_bytes += record.bytes.len(),
            Record::Input(record) => summary.raw_input_bytes += record.bytes.len(),
            Record::Resize(_)
            | Record::Mark(_)
            | Record::Snapshot(_)
            | Record::AgentEvent(_)
            | Record::SnapshotManifest(_)
            | Record::SnapshotBlob(_)
            | Record::SnapshotIndex(_) => {}
        }
    }
    for event in events {
        let ts = match event {
            AhrEvent::Data { ts_ns, data, .. } => {
                summary.data_events += 1;
                summary.total_data_bytes += data.len();
                *ts_ns
            }
            AhrEvent::Snapshot(snapshot) => {
                summary.snapshot_events += 1;
                snapshot.ts_ns
            }
            AhrEvent::Resize { ts_ns, .. } => {
                summary.resize_events += 1;
                *ts_ns
            }
            AhrEvent::AgentEvent { ts_ns, .. } => {
                summary.agent_events += 1;
                *ts_ns
            }
        };
        summary.first_timestamp_ns =
            Some(summary.first_timestamp_ns.map_or(ts, |first| first.min(ts)));
        summary.last_timestamp_ns = Some(summary.last_timestamp_ns.map_or(ts, |last| last.max(ts)));
    }
    summary
}

fn format_ahr_summary(summary: &AhrSummary) -> String {
    let mut out = format!(
        "Path:         {}\nEvents:       {}\nRaw records:  {}\nData:         {} ({} bytes)\nResize:       {}\nSnapshots:    {}\nAgent events: {}\nRaw data:     {} bytes\nRaw input:    {} bytes\nFirst ts ns:  {}\nLast ts ns:   {}\n",
        summary.path.display(),
        summary.event_count,
        summary.raw_record_count,
        summary.data_events,
        summary.total_data_bytes,
        summary.resize_events,
        summary.snapshot_events,
        summary.agent_events,
        summary.raw_data_bytes,
        summary.raw_input_bytes,
        summary
            .first_timestamp_ns
            .map(|ts| ts.to_string())
            .unwrap_or_else(|| "-".to_string()),
        summary
            .last_timestamp_ns
            .map(|ts| ts.to_string())
            .unwrap_or_else(|| "-".to_string()),
    );
    if !summary.raw_record_type_counts.is_empty() {
        out.push_str("Raw record types:\n");
        for (record_type, count) in &summary.raw_record_type_counts {
            out.push_str(&format!("  {record_type}: {count}\n"));
        }
    }
    out
}

impl SessionFileAgent {
    pub fn from_export_format(format: &str) -> Result<Self> {
        match format {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "goose" => Ok(Self::Goose),
            "opencode" => Ok(Self::Opencode),
            "grok" => Ok(Self::Grok),
            "gemini" => Ok(Self::Gemini),
            "qwen" => Ok(Self::Qwen),
            "copilot" => bail!(
                "Copilot events.jsonl is a read-only native format; AHR export to Copilot is not supported"
            ),
            "antigravity" | "agy" => Ok(Self::AntiGravity),
            _ => bail!(
                "unsupported session export format `{format}`; expected claude-code, codex, opencode, goose, grok, gemini, qwen, or antigravity"
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionFileAgent::ClaudeCode => "claude-code",
            SessionFileAgent::Codex => "codex",
            SessionFileAgent::Goose => "goose",
            SessionFileAgent::Opencode => "opencode",
            SessionFileAgent::Grok => "grok",
            SessionFileAgent::Gemini => "gemini",
            SessionFileAgent::Qwen => "qwen",
            SessionFileAgent::Copilot => "copilot",
            SessionFileAgent::AntiGravity => "antigravity",
        }
    }

    fn default_extension(self) -> &'static str {
        match self {
            SessionFileAgent::ClaudeCode => "jsonl",
            SessionFileAgent::Codex => "rollout.jsonl",
            SessionFileAgent::Goose => "jsonl",
            SessionFileAgent::Opencode => "json",
            SessionFileAgent::Grok => "jsonl",
            SessionFileAgent::Gemini => "jsonl",
            SessionFileAgent::Qwen => "jsonl",
            SessionFileAgent::Copilot => "jsonl",
            SessionFileAgent::AntiGravity => "jsonl",
        }
    }

    fn to_agent_type(self) -> AgentType {
        match self {
            SessionFileAgent::ClaudeCode => AgentType::ClaudeCode,
            SessionFileAgent::Codex => AgentType::Codex,
            SessionFileAgent::Goose => AgentType::Goose,
            SessionFileAgent::Opencode => AgentType::OpenCode,
            SessionFileAgent::Grok => AgentType::Grok,
            SessionFileAgent::Gemini => AgentType::Gemini,
            SessionFileAgent::Qwen => AgentType::Qwen,
            SessionFileAgent::Copilot => AgentType::Copilot,
            SessionFileAgent::AntiGravity => AgentType::AntiGravity,
        }
    }

    fn from_agent_type(agent_type: &AgentType) -> Option<Self> {
        match agent_type {
            AgentType::ClaudeCode => Some(SessionFileAgent::ClaudeCode),
            AgentType::Codex => Some(SessionFileAgent::Codex),
            AgentType::Goose => Some(SessionFileAgent::Goose),
            AgentType::OpenCode => Some(SessionFileAgent::Opencode),
            AgentType::Grok => Some(SessionFileAgent::Grok),
            AgentType::Gemini => Some(SessionFileAgent::Gemini),
            AgentType::Qwen => Some(SessionFileAgent::Qwen),
            AgentType::Copilot => Some(SessionFileAgent::Copilot),
            AgentType::AntiGravity => Some(SessionFileAgent::AntiGravity),
            AgentType::MockAgent | AgentType::Unknown(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEventKind, ToolResult};
    use ah_recorder::format::{RecData, RecInput, RecMark};
    use std::io::Write as _;
    use tempfile::TempDir;

    struct SessionFileTestLog {
        path: PathBuf,
    }

    impl SessionFileTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/session-file-cli");
            std::fs::create_dir_all(&directory)?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={name}\n"))?;
            Ok(Self { path })
        }

        fn append(&self, message: impl AsRef<str>) -> Result<()> {
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
            writeln!(file, "{}", message.as_ref())?;
            Ok(())
        }

        fn hint(&self) -> String {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({bytes} bytes)", self.path.display())
        }
    }

    fn copilot_native_fixture(cwd: &Path, session_id: &str) -> String {
        let start_id = uuid::Uuid::new_v4().to_string();
        let user_id = uuid::Uuid::new_v4().to_string();
        [
            serde_json::json!({
                "type": "session.start",
                "data": {
                    "sessionId": session_id,
                    "version": 1,
                    "producer": "copilot-agent",
                    "copilotVersion": "1.0.40",
                    "startTime": "2026-08-16T10:00:00.000Z",
                    "context": {"cwd": cwd}
                },
                "id": start_id,
                "timestamp": "2026-08-16T10:00:00.010Z",
                "parentId": null
            }),
            serde_json::json!({
                "type": "user.message",
                "data": {"content": "Inspect the Copilot session."},
                "id": user_id,
                "timestamp": "2026-08-16T10:00:01.000Z",
                "parentId": start_id
            }),
            serde_json::json!({
                "type": "assistant.message",
                "data": {"messageId": "message-1", "content": "Copilot session inspected."},
                "id": uuid::Uuid::new_v4().to_string(),
                "timestamp": "2026-08-16T10:00:02.000Z",
                "parentId": user_id
            }),
        ]
        .into_iter()
        .map(|event| event.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n"
    }

    fn sample_timeline(agent_type: AgentType) -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "session-file-cli-test".to_string(),
            PathBuf::from("/tmp/session-file-cli-test"),
        )
        .with_model("test-model")
        .with_provider("test-provider");
        let mut timeline = ObservedEventTimeline::new(agent_type, metadata);
        timeline.push_event(ObservedEvent::new(
            "user-1".to_string(),
            ObservedEventKind::UserMessage {
                content: "Please inspect this repository".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "assistant-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I will inspect the repository.".to_string(),
                is_thinking: false,
            },
            1,
        ));
        timeline.push_event(ObservedEvent::new(
            "tool-1".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({"command": "git status --short"}),
                result: ToolResult::success(""),
                duration_ms: 10,
            },
            2,
        ));
        timeline
    }

    #[tokio::test]
    async fn converts_claude_session_file_to_codex_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(".claude/projects/-tmp-session-file-cli-test/session.jsonl");
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        let output = temp.path().join("converted.rollout.jsonl");
        let result = convert_native_session_file(
            &input,
            &output,
            ConvertNativeSessionOptions {
                source_agent: None,
                target_agent: SessionFileAgent::Codex,
                up_to_event_index: None,
                message: Some("Continue from this converted session."),
                target_version: Some("0.128.0"),
                overwrite: false,
            },
        )
        .await
        .expect("convert session");

        assert_eq!(result.from, SessionFileAgent::ClaudeCode);
        assert_eq!(result.to, SessionFileAgent::Codex);
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("Continue from this converted session."));
    }

    #[tokio::test]
    async fn converts_claude_session_file_to_antigravity_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(".claude/projects/-tmp-session-file-cli-test/session.jsonl");
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        let output = temp.path().join("transcript.jsonl");
        let result = convert_native_session_file(
            &input,
            &output,
            ConvertNativeSessionOptions {
                source_agent: None,
                target_agent: SessionFileAgent::AntiGravity,
                up_to_event_index: None,
                message: Some("Continue from this converted session."),
                target_version: None,
                overwrite: false,
            },
        )
        .await
        .expect("convert session to antigravity");

        assert_eq!(result.from, SessionFileAgent::ClaudeCode);
        assert_eq!(result.to, SessionFileAgent::AntiGravity);
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        // agy's real transcript vocabulary: USER_INPUT for user turns,
        // PLANNER_RESPONSE for assistant turns, and a result entry typed after
        // the tool that ran. An earlier revision asserted `user`/`assistant`/
        // `tool_result`, a schema agy never emits.
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(
            output_text.contains("\"type\":\"USER_INPUT\""),
            "output: {output_text}"
        );
        assert!(
            output_text.contains("\"type\":\"PLANNER_RESPONSE\""),
            "output: {output_text}"
        );
        assert!(
            output_text.contains("\"source\":\"USER_EXPLICIT\""),
            "output: {output_text}"
        );
    }

    #[tokio::test]
    async fn converts_antigravity_session_file_to_claude_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(
            ".gemini/antigravity-cli/brain/conv-0001/.system_generated/logs/transcript.jsonl",
        );
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = AntiGravitySessionWriter::new();
        let timeline = sample_timeline(AgentType::AntiGravity);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate antigravity fixture");
        std::fs::write(&input, content.bytes).expect("write antigravity fixture");

        let output = temp.path().join("session.jsonl");
        let result = convert_native_session_file(
            &input,
            &output,
            ConvertNativeSessionOptions {
                source_agent: None,
                target_agent: SessionFileAgent::ClaudeCode,
                up_to_event_index: None,
                message: Some("Continue from this converted session."),
                target_version: Some("2.0.0"),
                overwrite: false,
            },
        )
        .await
        .expect("convert session from antigravity to claude");

        assert_eq!(result.from, SessionFileAgent::AntiGravity);
        assert_eq!(result.to, SessionFileAgent::ClaudeCode);
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(output_text.contains("Please inspect this repository"));
        assert!(output_text.contains("I will inspect the repository."));
    }

    #[test]
    fn discovers_known_native_session_files_under_directory() {
        let temp = TempDir::new().expect("temp dir");
        let claude = temp.path().join(".claude/projects/proj/session.jsonl");
        let codex = temp.path().join(".codex/sessions/2026/06/17/session.rollout.jsonl");
        let antigravity = temp.path().join(
            ".gemini/antigravity-cli/brain/conv-0001/.system_generated/logs/transcript.jsonl",
        );
        std::fs::create_dir_all(claude.parent().unwrap()).expect("claude parent");
        std::fs::create_dir_all(codex.parent().unwrap()).expect("codex parent");
        std::fs::create_dir_all(antigravity.parent().unwrap()).expect("antigravity parent");
        std::fs::write(&claude, "{}\n").expect("claude file");
        std::fs::write(&codex, "{}\n").expect("codex file");
        std::fs::write(&antigravity, "{}\n").expect("antigravity file");

        let files = discover_session_files(temp.path(), None).expect("discover");
        let agents = files.iter().map(|file| file.agent).collect::<Vec<_>>();

        assert!(agents.contains(&SessionFileAgent::ClaudeCode));
        assert!(agents.contains(&SessionFileAgent::Codex));
        assert!(agents.contains(&SessionFileAgent::AntiGravity));
    }

    #[tokio::test]
    async fn copilot_events_jsonl_is_discoverable_readable_and_explicitly_read_only() -> Result<()>
    {
        let log = SessionFileTestLog::new("copilot-native-read-only")?;
        let temp = TempDir::new().context("create Copilot session-file fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace)?;
        let session_id = uuid::Uuid::new_v4().to_string();
        let session_dir = temp.path().join(".copilot/session-state").join(&session_id);
        let events_path = session_dir.join("events.jsonl");
        std::fs::create_dir_all(&session_dir)?;
        std::fs::write(
            &events_path,
            copilot_native_fixture(&workspace, &session_id),
        )?;
        std::fs::write(
            session_dir.join("workspace.yaml"),
            "must_not_be_discovered: true\n",
        )?;
        std::fs::write(session_dir.join("checkpoint.jsonl"), "{}\n")?;

        let discovered = discover_session_files(temp.path(), None)?;
        let session = read_native_session(&events_path, None).await?;
        let converted = temp.path().join("converted.rollout.jsonl");
        let conversion = convert_native_session_file(
            &events_path,
            &converted,
            ConvertNativeSessionOptions {
                source_agent: None,
                target_agent: SessionFileAgent::Codex,
                up_to_event_index: None,
                message: None,
                target_version: Some("0.128.0"),
                overwrite: false,
            },
        )
        .await;
        let forbidden_output = temp.path().join("invented-copilot.jsonl");
        let read_only_error = convert_native_session_file(
            &events_path,
            &forbidden_output,
            ConvertNativeSessionOptions {
                source_agent: None,
                target_agent: SessionFileAgent::Copilot,
                up_to_event_index: None,
                message: None,
                target_version: None,
                overwrite: false,
            },
        )
        .await
        .expect_err("Copilot target conversion must remain read-only");
        log.append(format!(
            "events_path={}\ndiscovered={discovered:#?}\nsource_agent={:?}\nsession_id={}\nevents={:#?}\nconversion={conversion:#?}\nread_only_error={read_only_error:#}",
            events_path.display(),
            session.source_agent,
            session.timeline.session.session_id,
            session.events
        ))?;

        anyhow::ensure!(
            discovered.len() == 1
                && discovered[0].path == events_path
                && discovered[0].agent == SessionFileAgent::Copilot,
            "Copilot discovery did not select only events.jsonl: {discovered:#?}; {}",
            log.hint()
        );
        anyhow::ensure!(
            session.source_agent == SessionFileAgent::Copilot
                && session.timeline.agent_type == AgentType::Copilot
                && session.timeline.session.session_id == session_id
                && session.events.len() == 3
                && session.events[1].detected_at
                    == DateTime::parse_from_rfc3339("2026-08-16T10:00:01.000Z")?
                        .with_timezone(&Utc),
            "Copilot native reader lost identity, timestamps, or events: source={:?} id={} events={:#?}; {}",
            session.source_agent,
            session.timeline.session.session_id,
            session.events,
            log.hint()
        );
        let conversion = conversion
            .with_context(|| format!("convert Copilot source to Codex; {}", log.hint()))?;
        anyhow::ensure!(
            conversion.from == SessionFileAgent::Copilot
                && converted.is_file()
                && std::fs::read_to_string(&converted)?.contains("Copilot session inspected."),
            "Copilot read-side conversion did not use the parsed timeline; {}",
            log.hint()
        );
        anyhow::ensure!(
            read_only_error.to_string().contains("read-only native format")
                && !forbidden_output.exists(),
            "Copilot target path did not fail explicitly before writing: {read_only_error:#}; {}",
            log.hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn explicit_agent_directory_discovery_ignores_unrelated_files() {
        let temp = TempDir::new().expect("temp dir");
        let session = temp.path().join("session.jsonl");
        let unrelated = temp.path().join("README.md");
        std::fs::write(&session, "{}\n").expect("session file");
        std::fs::write(&unrelated, "not a native session file").expect("unrelated file");

        let files = discover_session_files(temp.path(), Some(SessionFileAgent::ClaudeCode))
            .expect("discover");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, session);
        assert_eq!(files[0].agent, SessionFileAgent::ClaudeCode);
    }

    #[tokio::test]
    async fn convert_command_accepts_explicit_source_format_for_one_file() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.jsonl");
        let output = temp.path().join("target.rollout.jsonl");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        SessionFileConvertArgs {
            input: input.clone(),
            from: Some(SessionFileAgent::ClaudeCode),
            to: SessionFileAgent::Codex,
            output: output.clone(),
            up_to_event_index: None,
            message: None,
            target_version: Some("0.128.0".to_string()),
            overwrite: false,
        }
        .run(false)
        .await
        .expect("convert via CLI args");

        let output_text = std::fs::read_to_string(output).expect("read output");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("I will inspect the repository."));
    }

    #[test]
    fn summarizes_empty_ahr_file() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("empty.ahr");
        std::fs::write(&ahr, []).expect("empty ahr");

        let events = read_ahr_events(&ahr).expect("read empty ahr");
        let records = read_ahr_records(&ahr).expect("read empty raw records");
        let summary = summarize_ahr_file(&ahr, &events, &records);

        assert_eq!(summary.event_count, 0);
        assert_eq!(summary.raw_record_count, 0);
        assert_eq!(summary.total_data_bytes, 0);
        assert_eq!(summary.first_timestamp_ns, None);
    }

    #[test]
    fn summarizes_raw_ahr_records_that_do_not_decode_to_events() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("raw-only/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        writer
            .append_record_sync(Record::Input(RecInput::new(10, b"secret".to_vec())))
            .expect("append input");
        writer
            .append_record_sync(Record::Mark(RecMark::new(20, 7, 8)))
            .expect("append mark");
        drop(writer);

        let events = read_ahr_events(&ahr).expect("read events");
        let records = read_ahr_records(&ahr).expect("read raw records");
        let summary = summarize_ahr_file(&ahr, &events, &records);

        assert_eq!(
            summary.event_count, 0,
            "raw input/mark records are intentionally not decoded as timeline events"
        );
        assert_eq!(summary.raw_record_count, 2);
        assert_eq!(summary.raw_input_bytes, 6);
        assert_eq!(summary.raw_record_type_counts.get("input"), Some(&1));
        assert_eq!(summary.raw_record_type_counts.get("mark"), Some(&1));
    }

    #[test]
    fn raw_record_json_omits_input_and_output_payloads() {
        let input_record = Record::Input(RecInput::new(10, b"typed-secret".to_vec()));
        let data_record = Record::Data(RecData::new(20, 5, b"terminal output".to_vec()));

        let input_json = serde_json::to_value(ahr_raw_record_json((0, &input_record)))
            .expect("serialize input record");
        let data_json = serde_json::to_value(ahr_raw_record_json((1, &data_record)))
            .expect("serialize data record");

        assert_eq!(input_json["type"], "input");
        assert_eq!(input_json["byte_len"], "typed-secret".len());
        assert!(
            !input_json.to_string().contains("typed-secret"),
            "raw input bytes must not be emitted by the metadata view"
        );
        assert_eq!(data_json["type"], "data");
        assert_eq!(data_json["byte_len"], "terminal output".len());
        assert!(
            !data_json.to_string().contains("terminal output"),
            "raw PTY output bytes must not be emitted by the metadata view"
        );
    }

    #[test]
    fn rejects_rest_recording_json_as_binary_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let ahr_json = temp.path().join("recording.json");
        std::fs::write(&ahr_json, r#"{"format":"ahr-json","events":[]}"#)
            .expect("write json recording");

        let err = read_ahr_events(&ahr_json).expect_err("REST JSON must not parse as AHR");
        let message = format!("{err:#}");
        assert!(
            message.contains("looks like JSON, not a binary AHR recording"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("ah session recording --json"),
            "error should point to the mistaken REST recording source: {message}"
        );
    }

    #[tokio::test]
    async fn exports_binary_ahr_session_events_to_codex_session_file() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("recordings/session-abc/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        let events = [
            (
                EVENT_TAG_USER_MESSAGE,
                SessionEvent::user_input(
                    "Please inspect auth.".to_string(),
                    "text",
                    None,
                    None,
                    10,
                ),
            ),
            (
                EVENT_TAG_AGENT_MESSAGE,
                SessionEvent::thought("Checking credential handling.".to_string(), None, 20),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                SessionEvent::tool_use(
                    "Bash".to_string(),
                    serde_json::json!({"command": "rg token"}).to_string(),
                    "tool-1".to_string(),
                    SessionToolStatus::Started,
                    30,
                ),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                SessionEvent::tool_result(
                    "Bash".to_string(),
                    "token.rs".to_string(),
                    "tool-1".to_string(),
                    SessionToolStatus::Completed,
                    40,
                ),
            ),
        ];
        for (idx, (tag, event)) in events.into_iter().enumerate() {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    1_700_000_000_000_000_000 + idx as u64,
                    idx as u32,
                    tag,
                    serde_json::to_vec(&event).expect("serialize event"),
                )))
                .expect("append event");
        }
        drop(writer);

        let output = temp.path().join("exported.rollout.jsonl");
        let result = export_ahr_to_native_session_file(&ahr, "codex", Some(&output))
            .await
            .expect("export AHR");

        assert_eq!(result.to, SessionFileAgent::Codex);
        assert_eq!(result.input_events, 4);
        assert!(result.output_bytes > 0);
        let output_text = std::fs::read_to_string(output).expect("read exported session file");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("Please inspect auth."));
        assert!(output_text.contains("Checking credential handling."));
        assert!(output_text.contains("rg token"));
        assert!(output_text.contains("token.rs"));
    }

    #[tokio::test]
    async fn imports_native_codex_session_file_to_binary_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.rollout.jsonl");
        let output = temp.path().join("imported/events.ahr");
        let timeline = sample_timeline(AgentType::Codex);
        let content = CodexSessionWriter::new("0.128.0".to_string())
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate codex fixture");
        std::fs::write(&input, content.bytes).expect("write codex session");

        let result =
            import_native_session_file_to_ahr(&input, Some(SessionFileAgent::Codex), Some(&output))
                .await
                .expect("import native session to AHR");

        assert_eq!(result.from, SessionFileAgent::Codex);
        assert_eq!(result.output, output);
        assert!(result.output_events >= timeline.len());
        assert!(result.output_bytes > 0);
        let events = read_ahr_events(&output).expect("read imported AHR events");
        assert_eq!(events.len(), result.output_events);
        let imported_timeline =
            ahr_events_to_timeline(&output, AgentType::Codex, &events).expect("AHR to timeline");
        assert_eq!(
            imported_timeline.session.session_id,
            "session-file-cli-test"
        );
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::UserMessage { content }
                    if content.contains("Please inspect this repository")
            )),
            "imported AHR should preserve user prompts"
        );
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::AgentMessage { content, .. }
                    if content.contains("I will inspect the repository.")
            )),
            "imported AHR should preserve agent messages"
        );
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::ToolExecution { args, .. }
                    if args.to_string().contains("git status --short")
            )),
            "imported AHR should preserve tool executions"
        );

        let roundtrip_native = temp.path().join("roundtrip.rollout.jsonl");
        let roundtrip =
            export_ahr_to_native_session_file(&output, "codex", Some(&roundtrip_native))
                .await
                .expect("export imported AHR");
        assert_eq!(roundtrip.input_events, result.output_events);
        let roundtrip_text = std::fs::read_to_string(roundtrip_native).expect("read roundtrip");
        assert!(roundtrip_text.contains("Please inspect this repository"));
        assert!(roundtrip_text.contains("I will inspect the repository."));
        assert!(roundtrip_text.contains("git status --short"));
    }

    #[tokio::test]
    async fn import_native_session_refuses_to_overwrite_existing_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.rollout.jsonl");
        let output = temp.path().join("existing.ahr");
        let timeline = sample_timeline(AgentType::Codex);
        let content = CodexSessionWriter::new("0.128.0".to_string())
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate codex fixture");
        std::fs::write(&input, content.bytes).expect("write codex session");
        std::fs::write(&output, b"keep me").expect("write existing output");

        let err =
            import_native_session_file_to_ahr(&input, Some(SessionFileAgent::Codex), Some(&output))
                .await
                .expect_err("existing output must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("refusing to overwrite existing AHR output"),
            "unexpected error: {message}"
        );
        assert_eq!(
            std::fs::read(&output).expect("read existing output"),
            b"keep me"
        );
    }

    #[tokio::test]
    async fn export_rejects_raw_ahr_without_native_timeline_events() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("recordings/raw-only/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        writer
            .append_record_sync(Record::Input(RecInput::new(10, b"typed command".to_vec())))
            .expect("append raw input");
        drop(writer);

        let output = temp.path().join("exported.rollout.jsonl");
        let err = export_ahr_to_native_session_file(&ahr, "codex", Some(&output))
            .await
            .expect_err("raw-only AHR must not silently export as an empty native session");
        let message = format!("{err:#}");

        assert!(
            message.contains("contains 1 raw AHR records but no native-agent timeline events"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("ah session-file inspect-ahr --raw-records"),
            "error should point at raw record inspection: {message}"
        );
        assert!(
            !output.exists(),
            "failed export must not create a misleading native session file"
        );
    }
}
