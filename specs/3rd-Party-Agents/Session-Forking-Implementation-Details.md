# Session Forking Implementation Details

## Summary

This document specifies how Agent Harbor enables session forking (time-travel branching) for third-party AI coding agents. The core challenge is maintaining precise alignment between:

1. **Filesystem snapshots** — captured at tool boundaries via CoW providers
2. **Agent session state** — stored in agent-specific session files (JSONL, JSON, etc.)
3. **Expected events** — derived from LLM responses (observed via proxy or scenario)
4. **Terminal output mapping** — associating snapshots with specific output rows

The goal is to enable users to branch any agent session at any snapshotted moment, with the forked session containing precisely the conversation history up to that point, ready for the agent to resume with injected instructions.

## Architecture Overview

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                         SESSION FORKING PIPELINE                                 │
│                                                                                  │
│  ┌──────────────────────────────────────────────────────────────────────────┐   │
│  │  1. EXPECTED EVENT COLLECTION (LLM Response Layer)                        │   │
│  │     • LLM API Proxy intercepts and records tool_use suggestions          │   │
│  │     • Scenario files provide deterministic expected events                │   │
│  │     • Builds ExpectedEventTimeline data structure                        │   │
│  └────────────────────────────────────────┬─────────────────────────────────┘   │
│                                           │                                      │
│  ┌────────────────────────────────────────▼─────────────────────────────────┐   │
│  │  2. OBSERVED EVENT CAPTURE (Agent Execution Layer)                        │   │
│  │     • Command-tracing shim captures actual tool executions               │   │
│  │     • ACP notifications report tool calls and results                     │   │
│  │     • Agent hooks (PostToolUse) signal execution boundaries              │   │
│  │     • Builds ObservedEventTimeline data structure                        │   │
│  └────────────────────────────────────────┬─────────────────────────────────┘   │
│                                           │                                      │
│  ┌────────────────────────────────────────▼─────────────────────────────────┐   │
│  │  3. SNAPSHOT CREATION (FS Snapshot Layer)                                 │   │
│  │     • Triggered at tool completion boundaries                             │   │
│  │     • FilteredSnapshotPolicy uses ExpectedEventTimeline as filter        │   │
│  │     • FsSnapshot created with metadata linking to event indices          │   │
│  │     • Records stored in AHR file with REC_SNAPSHOT records               │   │
│  └────────────────────────────────────────┬─────────────────────────────────┘   │
│                                           │                                      │
│  ┌────────────────────────────────────────▼─────────────────────────────────┐   │
│  │  4. SESSION FILE SYNTHESIS (Session Writer Layer)                         │   │
│  │     • AgentSessionWriter trait per agent type                             │   │
│  │     • Generates session file from ObservedEventTimeline                   │   │
│  │     • Trims to exact snapshot boundary                                    │   │
│  │     • Handles agent-specific format requirements                          │   │
│  └──────────────────────────────────────────────────────────────────────────┘   │
│                                                                                  │
└─────────────────────────────────────────────────────────────────────────────────┘
```

## Core Data Structures

### ExpectedEventTimeline

Derived from LLM responses (proxy or scenario), this tracks what the agent is expected to do:

```rust
/// Events we expect the agent to perform, derived from LLM responses
#[derive(Debug, Clone)]
pub struct ExpectedEventTimeline {
    /// Ordered list of expected events
    pub events: Vec<ExpectedEvent>,
    /// Source of the expectations (proxy observation or scenario file)
    pub source: ExpectedEventSource,
}

#[derive(Debug, Clone)]
pub enum ExpectedEventSource {
    /// Events derived from intercepted LLM API responses
    LlmProxy { session_id: String, request_ids: Vec<String> },
    /// Events from a deterministic scenario file
    Scenario { path: PathBuf, name: String },
}

#[derive(Debug, Clone)]
pub struct ExpectedEvent {
    /// Unique identifier for matching with observed events
    pub id: String,
    /// Type of expected action
    pub kind: ExpectedEventKind,
    /// Timestamp when the LLM response was received
    pub llm_response_ts: DateTime<Utc>,
    /// Position in the LLM response (for multi-tool responses)
    pub response_index: u32,
}

#[derive(Debug, Clone)]
pub enum ExpectedEventKind {
    /// Agent is expected to invoke a tool
    ToolUse {
        tool_name: String,
        /// Tool-specific arguments (for matching)
        args_signature: ToolArgsSignature,
        /// Whether this tool may modify files
        may_modify_fs: bool,
    },
    /// Agent is expected to produce text output
    TextResponse {
        /// Hash of expected content (for matching)
        content_hash: u64,
    },
    /// Agent is expected to edit a file
    FileEdit {
        path: PathBuf,
        expected_changes: FileChangeExpectation,
    },
}

/// Signature of tool arguments for matching (not exact values)
#[derive(Debug, Clone)]
pub struct ToolArgsSignature {
    /// Tool-specific key-value pairs that identify the operation
    pub identifying_args: HashMap<String, ArgMatcher>,
}

#[derive(Debug, Clone)]
pub enum ArgMatcher {
    Exact(serde_json::Value),
    PathPrefix(PathBuf),
    Pattern(String),
    Any,
}
```

### ObservedEventTimeline

Captures what the agent actually did:

```rust
/// Events actually observed from agent execution
#[derive(Debug, Clone)]
pub struct ObservedEventTimeline {
    /// Ordered list of observed events
    pub events: Vec<ObservedEvent>,
    /// Agent type for format-specific handling
    pub agent_type: AgentType,
    /// Session metadata
    pub session: SessionMetadata,
}

#[derive(Debug, Clone)]
pub struct ObservedEvent {
    /// Event identifier (may match ExpectedEvent.id)
    pub id: String,
    /// Type of observed action
    pub kind: ObservedEventKind,
    /// When the event started
    pub started_at: DateTime<Utc>,
    /// When the event completed (if applicable)
    pub completed_at: Option<DateTime<Utc>>,
    /// Associated snapshot ID (if a snapshot was taken)
    pub snapshot_id: Option<SnapshotId>,
    /// Byte offset in PTY stream (for terminal mapping)
    pub pty_byte_offset: u64,
    /// Index of matched expected event (if any)
    pub matched_expected_index: Option<usize>,
}

#[derive(Debug, Clone)]
pub enum ObservedEventKind {
    /// Tool execution observed
    ToolExecution {
        tool_name: String,
        args: serde_json::Value,
        result: ToolResult,
        /// Duration of execution
        duration_ms: u64,
    },
    /// File modification observed
    FileModification {
        path: PathBuf,
        lines_added: u32,
        lines_removed: u32,
        /// Hash of file content after modification
        content_hash: u64,
    },
    /// Terminal command execution
    TerminalCommand {
        command: String,
        exit_code: Option<i32>,
        stdout_size: u64,
        stderr_size: u64,
    },
    /// Agent message chunk
    AgentMessage {
        content: String,
        is_thinking: bool,
    },
}
```

### SnapshotEventAssociation

Links snapshots to both expected and observed events:

```rust
/// Association between a snapshot and the events it captures
#[derive(Debug, Clone)]
pub struct SnapshotEventAssociation {
    /// The filesystem snapshot
    pub snapshot_ref: SnapshotRef,
    /// Index into ExpectedEventTimeline (if matched)
    pub expected_event_index: Option<usize>,
    /// Index into ObservedEventTimeline
    pub observed_event_index: usize,
    /// PTY byte offset for terminal mapping
    pub pty_byte_offset: u64,
    /// Terminal line index (computed during replay)
    pub terminal_line_index: Option<LineIndex>,
}
```

## Event Collection Strategies

### LLM API Proxy Collection

When the LLM API Proxy is enabled, it intercepts all LLM responses and extracts tool use suggestions:

```rust
impl LlmProxyEventCollector {
    /// Called when a streaming response chunk is received
    pub fn on_response_chunk(&mut self, chunk: &StreamingChunk) {
        match chunk {
            StreamingChunk::ToolUse { id, name, input } => {
                let expected = ExpectedEvent {
                    id: id.clone(),
                    kind: ExpectedEventKind::ToolUse {
                        tool_name: name.clone(),
                        args_signature: self.compute_signature(name, input),
                        may_modify_fs: self.tool_may_modify_fs(name, input),
                    },
                    llm_response_ts: Utc::now(),
                    response_index: self.current_response_tool_count,
                };
                self.timeline.events.push(expected);
            }
            StreamingChunk::Text { content } => {
                // Track text for potential matching
            }
            // ... other chunk types
        }
    }

    /// Determine if a tool invocation may modify the filesystem
    fn tool_may_modify_fs(&self, name: &str, input: &serde_json::Value) -> bool {
        match name {
            "write_file" | "Write" | "edit_file" | "Edit" => true,
            "Bash" | "bash" | "runCmd" | "terminal" => {
                // Analyze command to determine if it may modify files
                self.analyze_command_for_mutations(input)
            }
            "read_file" | "Read" | "grep" | "Grep" | "find" | "Glob" => false,
            _ => true, // Conservative default
        }
    }
}
```

### Scenario-Based Collection

For integration tests using scenario files, expected events are extracted at load time:

```rust
impl ScenarioEventCollector {
    pub fn from_scenario(scenario: &Scenario) -> Self {
        let mut events = Vec::new();

        for timeline_event in &scenario.timeline {
            match timeline_event {
                TimelineEvent::AgentToolUse { tool_name, args, .. } => {
                    events.push(ExpectedEvent {
                        id: generate_event_id(),
                        kind: ExpectedEventKind::ToolUse {
                            tool_name: tool_name.clone(),
                            args_signature: ToolArgsSignature::from_value(args),
                            may_modify_fs: scenario_tool_may_modify_fs(tool_name, args),
                        },
                        llm_response_ts: Utc::now(),
                        response_index: 0,
                    });
                }
                TimelineEvent::AgentEdits { path, lines_added, lines_removed } => {
                    events.push(ExpectedEvent {
                        id: generate_event_id(),
                        kind: ExpectedEventKind::FileEdit {
                            path: path.clone(),
                            expected_changes: FileChangeExpectation {
                                lines_added: *lines_added,
                                lines_removed: *lines_removed,
                            },
                        },
                        llm_response_ts: Utc::now(),
                        response_index: 0,
                    });
                }
                _ => {}
            }
        }

        Self {
            timeline: ExpectedEventTimeline {
                events,
                source: ExpectedEventSource::Scenario {
                    path: scenario.path.clone(),
                    name: scenario.name.clone(),
                },
            },
        }
    }
}
```

### Agent Hook Collection (Claude Code)

For Claude Code, we use the hook system to capture observed events:

```rust
/// Hook handler for Claude Code PostToolUse events
impl ClaudeCodeHookHandler {
    pub fn on_post_tool_use(&mut self, hook_input: &HookInput) -> Result<HookResponse> {
        let event = ObservedEvent {
            id: hook_input.tool_use_id.clone(),
            kind: ObservedEventKind::ToolExecution {
                tool_name: hook_input.tool_name.clone(),
                args: hook_input.tool_input.clone(),
                result: self.parse_tool_result(&hook_input.tool_result),
                duration_ms: hook_input.duration_ms,
            },
            started_at: hook_input.started_at,
            completed_at: Some(Utc::now()),
            snapshot_id: None, // Will be set after snapshot creation
            pty_byte_offset: self.current_pty_offset,
            matched_expected_index: self.match_expected_event(&hook_input),
        };

        self.timeline.events.push(event);

        // Trigger snapshot creation if this event modifies files
        if self.should_create_snapshot(&event) {
            self.trigger_snapshot_creation(&event)?;
        }

        Ok(HookResponse::Continue)
    }
}
```

## Snapshot Creation Policy

### FilteredSnapshotPolicy

Uses the ExpectedEventTimeline to filter which events trigger snapshots:

```rust
/// Policy for deciding when to create snapshots
pub struct FilteredSnapshotPolicy {
    /// Expected events that should trigger snapshots
    expected_timeline: Option<ExpectedEventTimeline>,
    /// Minimum interval between snapshots (to prevent thrashing)
    min_interval_ms: u64,
    /// Last snapshot timestamp
    last_snapshot_ts: Option<DateTime<Utc>>,
}

impl FilteredSnapshotPolicy {
    /// Determine if an observed event should trigger a snapshot
    pub fn should_snapshot(&self, observed: &ObservedEvent) -> SnapshotDecision {
        // Rate limiting
        if let Some(last_ts) = self.last_snapshot_ts {
            let elapsed = Utc::now() - last_ts;
            if elapsed.num_milliseconds() < self.min_interval_ms as i64 {
                return SnapshotDecision::Skip(SkipReason::RateLimited);
            }
        }

        // Check if event matches expected timeline
        if let Some(ref expected) = self.expected_timeline {
            if let Some(matched_idx) = self.find_matching_expected(observed, expected) {
                let matched = &expected.events[matched_idx];
                if self.event_may_modify_fs(matched) {
                    return SnapshotDecision::Create {
                        expected_index: Some(matched_idx),
                        priority: SnapshotPriority::High,
                    };
                }
            } else {
                // Event not in expected timeline - snapshot only for safety
                return SnapshotDecision::Create {
                    expected_index: None,
                    priority: SnapshotPriority::Low,
                };
            }
        }

        // No expected timeline - snapshot all FS-modifying events
        if self.observed_may_modify_fs(observed) {
            return SnapshotDecision::Create {
                expected_index: None,
                priority: SnapshotPriority::Normal,
            };
        }

        SnapshotDecision::Skip(SkipReason::NoFsModification)
    }
}
```

## Session File Synthesis

### AgentSessionWriter Trait

Each agent type implements this trait to generate session files:

```rust
/// Trait for generating agent-specific session files
pub trait AgentSessionWriter: Send + Sync {
    /// Agent type this writer handles
    fn agent_type(&self) -> AgentType;

    /// Generate a complete session file from observed events
    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent>;

    /// Trim an existing session file to a specific event boundary
    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> Result<SessionFileContent>;

    /// Inject a user message at the end of a session file
    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> Result<()>;

    /// File extension for this agent's session files
    fn file_extension(&self) -> &'static str;

    /// Storage location pattern for session files
    fn storage_pattern(&self, project_path: &Path) -> PathBuf;
}

/// Content of a session file (format-agnostic)
pub struct SessionFileContent {
    /// Raw bytes to write
    pub bytes: Vec<u8>,
    /// MIME type (application/x-jsonlines, application/json, etc.)
    pub mime_type: &'static str,
    /// Checksum for validation
    pub checksum: String,
}
```

### Claude Code Session Writer

```rust
impl AgentSessionWriter for ClaudeCodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::ClaudeCode
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent> {
        let mut lines = Vec::new();
        let mut parent_uuid: Option<String> = None;

        for (idx, event) in timeline.events.iter().take(up_to_event_index + 1).enumerate() {
            match &event.kind {
                ObservedEventKind::AgentMessage { content, is_thinking } => {
                    let entry = ClaudeSessionEntry {
                        parent_uuid: parent_uuid.clone(),
                        is_sidechain: false,
                        user_type: "external".to_string(),
                        cwd: session_metadata.cwd.to_string_lossy().to_string(),
                        session_id: session_metadata.session_id.clone(),
                        version: session_metadata.agent_version.clone(),
                        git_branch: session_metadata.git_branch.clone(),
                        r#type: "assistant".to_string(),
                        message: ClaudeMessage {
                            role: "assistant".to_string(),
                            content: vec![ClaudeContent::Text {
                                r#type: "text".to_string(),
                                text: content.clone(),
                            }],
                        },
                        uuid: generate_uuid(),
                        timestamp: event.started_at.to_rfc3339(),
                    };
                    parent_uuid = Some(entry.uuid.clone());
                    lines.push(serde_json::to_string(&entry)?);
                }
                ObservedEventKind::ToolExecution { tool_name, args, result, .. } => {
                    // Generate tool_use entry
                    let tool_use_entry = self.create_tool_use_entry(
                        tool_name, args, &parent_uuid, session_metadata, event
                    )?;
                    parent_uuid = Some(tool_use_entry.uuid.clone());
                    lines.push(serde_json::to_string(&tool_use_entry)?);

                    // Generate tool_result entry
                    let tool_result_entry = self.create_tool_result_entry(
                        tool_name, result, &parent_uuid, session_metadata, event
                    )?;
                    parent_uuid = Some(tool_result_entry.uuid.clone());
                    lines.push(serde_json::to_string(&tool_result_entry)?);
                }
                // ... other event types
            }
        }

        Ok(SessionFileContent {
            bytes: lines.join("\n").into_bytes(),
            mime_type: "application/x-jsonlines",
            checksum: compute_checksum(&lines),
        })
    }

    fn storage_pattern(&self, project_path: &Path) -> PathBuf {
        let encoded_path = project_path
            .to_string_lossy()
            .replace('/', "-");
        PathBuf::from(format!("~/.claude/projects/{}", encoded_path))
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }
}
```

### Codex Session Writer

```rust
impl AgentSessionWriter for CodexSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent> {
        let mut lines = Vec::new();

        // Write session_meta as first line
        let meta = CodexRolloutLine {
            timestamp: session_metadata.started_at.to_rfc3339(),
            r#type: "session_meta".to_string(),
            payload: CodexSessionMeta {
                meta: CodexMeta {
                    id: session_metadata.session_id.clone(),
                    timestamp: session_metadata.started_at.to_rfc3339(),
                    cwd: session_metadata.cwd.to_string_lossy().to_string(),
                    originator: "codex-cli".to_string(),
                    cli_version: session_metadata.agent_version.clone(),
                    instructions: None,
                },
                git: session_metadata.git_info.clone(),
            },
        };
        lines.push(serde_json::to_string(&meta)?);

        // Write events as response items
        for event in timeline.events.iter().take(up_to_event_index + 1) {
            let item = self.event_to_rollout_item(event, session_metadata)?;
            lines.push(serde_json::to_string(&item)?);
        }

        Ok(SessionFileContent {
            bytes: lines.join("\n").into_bytes(),
            mime_type: "application/x-jsonlines",
            checksum: compute_checksum(&lines),
        })
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        let now = Utc::now();
        PathBuf::from(format!(
            "~/.codex/sessions/{}/{:02}/{:02}",
            now.year(), now.month(), now.day()
        ))
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }
}
```

## Terminal Output Mapping

### Integrating with AHR Recording

The AHR (Agent Harbor Recording) format stores PTY byte offsets for each snapshot:

```rust
/// REC_SNAPSHOT record in AHR file
struct RecSnapshot {
    header: RecHeader,      // tag=REC_SNAPSHOT
    snapshot_id: u64,       // ID of the snapshot created
    anchor_byte: u64,       // PTY byte offset at snapshot time
    label_len: u16,         // Length of optional label
    label: Vec<u8>,         // UTF-8 label
    // Extended fields for session forking:
    expected_event_index: Option<u32>,  // Index into ExpectedEventTimeline
    observed_event_index: u32,          // Index into ObservedEventTimeline
}
```

### Computing Terminal Line Associations

During replay, TerminalState maps byte offsets to line indices:

```rust
impl TerminalState {
    /// Given a snapshot with a byte offset, find the associated terminal line
    pub fn line_for_snapshot(&self, snapshot: &SnapshotEventAssociation) -> LineIndex {
        // Binary search through our byte-offset-to-line mapping
        let byte_offset = snapshot.pty_byte_offset;
        self.byte_offset_line_map
            .partition_point(|&(offset, _)| offset < byte_offset)
            .saturating_sub(1)
            .map(|idx| self.byte_offset_line_map[idx].1)
            .unwrap_or(LineIndex(0))
    }

    /// Associate all snapshots with their terminal lines after replay
    pub fn associate_snapshots_with_lines(
        &self,
        snapshots: &mut [SnapshotEventAssociation]
    ) {
        for snapshot in snapshots {
            snapshot.terminal_line_index = Some(self.line_for_snapshot(snapshot));
        }
    }
}
```

## Session Forking Flow

### Complete Fork Operation

```rust
impl SessionForker {
    /// Fork a session from a specific snapshot
    pub async fn fork_session(
        &self,
        original_session_id: &str,
        snapshot_id: &SnapshotId,
        injected_message: &str,
    ) -> Result<ForkedSession> {
        // 1. Load original session data
        let session_data = self.session_store.load(original_session_id)?;
        let timeline = session_data.observed_timeline;

        // 2. Find the snapshot and its associated event index
        let snapshot_assoc = session_data.snapshots
            .iter()
            .find(|s| &s.snapshot_ref.id == snapshot_id)
            .ok_or(Error::SnapshotNotFound)?;

        let event_index = snapshot_assoc.observed_event_index;

        // 3. Create a writable workspace from the snapshot
        let workspace = self.fs_provider.branch_from_snapshot(
            &snapshot_assoc.snapshot_ref,
            WorkingCopyMode::CowOverlay,
        )?;

        // 4. Generate the session file trimmed to the snapshot boundary
        let writer = self.get_session_writer(session_data.agent_type)?;
        let mut session_content = writer.generate_session_file(
            &timeline,
            event_index,
            &session_data.metadata,
        )?;

        // 5. Inject the user's new message
        writer.inject_message(&mut session_content, injected_message)?;

        // 6. Write the session file to the forked workspace
        let session_path = self.compute_session_path(&workspace, session_data.agent_type)?;
        std::fs::write(&session_path, &session_content.bytes)?;

        // 7. Prepare the agent launch configuration
        let launch_config = AgentLaunchConfig {
            agent_type: session_data.agent_type,
            workspace_path: workspace.exec_path.clone(),
            session_path: Some(session_path),
            resume_mode: AgentResumeMode::FromSessionFile,
            // ... other config
        };

        Ok(ForkedSession {
            session_id: generate_session_id(),
            workspace,
            launch_config,
            parent_session_id: original_session_id.to_string(),
            fork_snapshot_id: snapshot_id.clone(),
            fork_event_index: event_index,
        })
    }
}
```

## Handling Asynchronous Session File Writes

### The Timing Problem

Third-party agents write their session files asynchronously with respect to actual tool executions. This creates several challenges:

1. **Session files may lag behind tool executions** — The file edit completes, but the session entry isn't written yet
2. **Session files may be written in batches** — Multiple events written together after a delay
3. **Buffering and flushing timing varies** — Different agents have different write patterns

### Solutions

#### 1. Generate Session Files Independently

Rather than relying on the agent's natural session files, we maintain our own ObservedEventTimeline and generate session files on-demand:

```rust
/// Our session file generation doesn't depend on the agent's timing
impl SessionForker {
    pub async fn fork_session(&self, ...) -> Result<ForkedSession> {
        // We generate the session file from our ObservedEventTimeline
        // This is independent of when the agent wrote its own session file
        let session_content = writer.generate_session_file(
            &self.observed_timeline,  // Our timeline, not the agent's file
            event_index,
            &session_data.metadata,
        )?;
        // ...
    }
}
```

#### 2. Synchronization Points for Verification (Optional)

For debugging and verification, we can compare our generated content with the agent's actual file:

```rust
impl SessionVerifier {
    /// Verify our generated session matches the agent's file (for debugging)
    pub async fn verify_session_consistency(
        &self,
        generated: &SessionFileContent,
        agent_session_path: &Path,
    ) -> VerificationResult {
        // Wait for agent's session file to stabilize
        let agent_content = self.wait_for_stable_content(agent_session_path).await?;

        // Parse both and compare events
        let our_events = self.parse_session_events(&generated.bytes)?;
        let agent_events = self.parse_session_events(&agent_content)?;

        // Compare (allowing for timing and formatting differences)
        self.compare_event_sequences(&our_events, &agent_events)
    }
}
```

#### 3. Hook-Based Confirmation (Claude Code)

For agents with hooks, we can get confirmation of session writes:

```rust
/// Claude Code SessionEnd hook can confirm session is written
impl ClaudeCodeHookHandler {
    pub fn on_session_end(&mut self, hook_input: &SessionEndHookInput) -> Result<HookResponse> {
        // Session file path is available here
        let session_path = &hook_input.transcript_path;

        // Verify our ObservedEventTimeline matches the final session
        self.verify_timeline_matches_session(session_path)?;

        Ok(HookResponse::Continue)
    }
}
```

## Integration Testing Strategy

### Test Harness Setup

```rust
/// Test harness for session forking integration tests
pub struct SessionForkingTestHarness {
    /// LLM API Proxy (captures expected events)
    proxy: LlmApiProxy,
    /// Agent under test
    agent_launcher: AgentLauncher,
    /// FS snapshot provider
    fs_provider: Box<dyn FsSnapshotProvider>,
    /// AHR recorder
    recorder: AgentRecorder,
    /// Session writer for the target agent
    session_writer: Box<dyn AgentSessionWriter>,
}

impl SessionForkingTestHarness {
    /// Run a scenario and verify session forking works correctly
    pub async fn test_session_forking(&self, scenario: &Scenario) -> Result<()> {
        // 1. Extract expected events from scenario
        let expected_timeline = ScenarioEventCollector::from_scenario(scenario);

        // 2. Launch agent with scenario and capture observed events
        let observed_timeline = self.run_scenario_and_capture(scenario).await?;

        // 3. Verify snapshots were created at expected boundaries
        self.verify_snapshot_placement(&expected_timeline, &observed_timeline)?;

        // 4. For each snapshot, verify we can generate a valid session file
        for snapshot in observed_timeline.snapshots() {
            let generated = self.session_writer.generate_session_file(
                &observed_timeline,
                snapshot.observed_event_index,
                &observed_timeline.session,
            )?;

            // Verify the generated session file is valid
            self.verify_session_file_valid(&generated, snapshot)?;
        }

        // 5. Test actual fork operation
        let fork_snapshot = &observed_timeline.snapshots()[0];
        let forked = self.fork_session(
            &observed_timeline.session.session_id,
            &fork_snapshot.snapshot_ref.id,
            "Test follow-up message",
        ).await?;

        // 6. Verify forked session can resume
        self.verify_forked_session_resumes(&forked).await?;

        Ok(())
    }
}
```

### Test Scenarios

1. **Single tool use with file edit**
   - Scenario: Agent creates a file
   - Verify: One snapshot created, session file trimmed correctly

2. **Multiple tool uses in sequence**
   - Scenario: Agent reads, modifies, then verifies a file
   - Verify: Snapshots at modification boundaries, session file preserves order

3. **Parallel tool executions**
   - Scenario: Agent launches background tasks
   - Verify: Snapshots capture correct state ordering

4. **Session resume after fork**
   - Scenario: Fork from mid-session, inject message, resume agent
   - Verify: Agent continues from correct state with new message

## Agent-Specific Considerations

### Claude Code

- **Session format**: JSONL with parent-child UUID linking
- **Hook support**: `PostToolUse` provides execution boundaries
- **Resume mechanism**: `--resume <session-id>` or `--continue`
- **Native fork**: `--resume <session-id> --fork-session` copies the history into a
  new session ID and leaves the original unchanged; it forks at the end of the
  saved history, or at a given transcript entry with the undocumented
  `--resume-session-at <entry uuid>`, so a fork at an arbitrary earlier point
  otherwise needs a trimmed session file
  ([Claude Code](Claude-Code.md#session-continuation-conversation-resume)). On
  2.1.272 the fork reproduces the parent's request prefix
  ([Prompt Caching → Measured Fork Matrix](Prompt-Caching.md#measured-fork-matrix))
- **Path encoding**: Project paths encoded with `/` → `-`
- **Challenges**: Must maintain UUID chain integrity when trimming

### Codex

- **Session format**: JSONL "rollout" files with session_meta header
- **Hook support**: `notify` config for turn completion (not per-tool)
- **Resume mechanism**: `codex resume <session-id>` or `codex resume --last`
- **Native fork**: `codex exec fork [--ephemeral] <session-id>` headless, `codex fork`
  interactive; the app-server's `thread/fork` forks a thread inside a running server
  ([Persistent Agents](../Persistent-Agents.md#how-a-fork-is-made)). On 0.154.0 a
  durable fork reproduces the parent's request prefix under its own cache key, and
  an ephemeral one loses the goal tools and the prefix with them
  ([Prompt Caching → Measured Fork Matrix](Prompt-Caching.md#measured-fork-matrix))
- **Path structure**: Date-based directories under `~/.codex/sessions/`
- **Challenges**: Resume preserves only conversation context, not all flags

### OpenCode

- **Session format**: Internal representation, JSON export
- **Hook support**: No per-step hooks documented
- **Resume mechanism**: `--continue` or `--session <id>`
- **Native fork**: ACP `session/fork`, advertised in `sessionCapabilities` by
  1.14.31 and the mechanism a short-lived fork uses
  ([Persistent Agents](../Persistent-Agents.md#how-a-fork-is-made));
  `opencode run --session <id> --fork` also exists but persists the fork. An
  opencode parent run outside ACP cannot be forked: every session lives in one
  database, so it is not reconstructed
- **Turn completion**: before 1.18.14 the end of a reply can follow the
  `session/prompt` response, so the ACP host waits for the session to fall
  silent before taking a fork's answer as complete
  ([OpenCode → Turn Completion Over ACP](OpenCode.md#turn-completion-over-acp))
- **Path structure**: Platform-specific config directories
- **Challenges**: Limited session format documentation

### Goose

- **Session format**: JSONL with header metadata
- **Hook support**: No per-step hooks, extensions available
- **Resume mechanism**: `goose session --resume` or `--name <name>`
- **Path structure**: `~/.local/share/goose/sessions/`
- **Challenges**: Internal format not fully specified

## Future Work

### Cross-Agent Session Forking

The holy grail: start a session with one agent, fork and continue with another.

```rust
/// Future: Convert session between agent formats
pub trait SessionConverter {
    fn convert(
        &self,
        source_timeline: &ObservedEventTimeline,
        source_agent: AgentType,
        target_agent: AgentType,
    ) -> Result<SessionFileContent>;
}
```

This requires:

- Common event representation (our ObservedEventTimeline)
- Tool name mapping between agents
- Handling agent-specific capabilities/limitations

### eBPF-Based Event Capture

For agents without hooks, capture events at the kernel level:

- PTY I/O capture
- File system mutation detection
- Process execution tracking

## References

- [Agent Time-Travel](../Agent-Time-Travel.md) — Overall time travel specification
- [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md) — Snapshot provider abstraction
- [ah-agent-record](../ah-agent-record.md) — Recording format and terminal mapping
- [Claude-Session-File-Format](../../docs/research/Claude-Session-File-Format.md) — Claude format details
- [Codex-Session-File-Format](../../docs/research/Codex-Session-File-Format.md) — Codex format details
- [Scenario-Format](../Scenario-Format.md) — Test scenario format for expected events
