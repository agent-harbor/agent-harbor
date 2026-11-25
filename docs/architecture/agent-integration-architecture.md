# Agent Integration Architecture

This document explains how third-party coding agents integrate with Agent Harbor. It covers the two execution modes, event capture pipelines, and the testing infrastructure.

## Overview

Agent Harbor supports multiple third-party coding agents (Claude Code, Codex, Goose, Gemini CLI, Cursor CLI, Grok Build, etc.). Each agent has different capabilities, output formats, and session file structures. Agent Harbor provides a unified abstraction layer that:

1. **Launches agents** with configured credentials, working directories, and MCP servers
2. **Captures events** (tool executions, agent messages, file modifications)
3. **Records sessions** for replay and analysis
4. **Enables session forking** to explore alternative approaches from any point

## Two Execution Modes

Agent Harbor supports two fundamentally different execution modes, depending on whether the agent implements the ACP (Agent Control Protocol) or runs in its native terminal UI.

### ACP Mode (Protocol-Based)

```
┌─────────────────────┐         ACP Protocol          ┌──────────────────┐
│   Agent Harbor      │◄────────────────────────────►│   ACP Agent      │
│   (ACP Client)      │    (JSON-RPC over stdio)      │   (e.g., mock)   │
└─────────────────────┘                               └──────────────────┘
         │
         ▼
┌─────────────────────┐
│ ObservedEventTimeline│
│  - ToolExecution    │
│  - AgentMessage     │
│  - FileModification │
└─────────────────────┘
```

**How it works:**

- Agent Harbor acts as the ACP Client, receiving structured protocol messages
- The agent reports tool use, results, and messages through ACP JSON-RPC
- Full visibility into agent actions via protocol - no parsing needed
- Agent Harbor executes tools on behalf of the agent (sandboxed)

**Agents supporting ACP:**

- `mock-agent` (test agent)
- Claude Code
- Codex (OpenAI CLI)
- Goose
- OpenCode
- Grok Build (`grok agent stdio`)
- MiniMax Code (`mcode acp`)
- `agy` / AntiGravity
- Any external agent with an ACP adapter

**Advantages:**

- Complete visibility into agent actions
- Structured data, no parsing ambiguity
- Agent Harbor controls tool execution

### Native TUI Mode (Terminal UI Interception)

```
┌─────────────────────┐                              ┌──────────────────┐
│   Agent Harbor      │◄───── PTY output stream ─────│  Native Agent    │
│   (Terminal Host)   │                              │  (Claude Code,   │
└─────────────────────┘                              │   Codex, etc.)   │
         │                                           └──────────────────┘
         │                                                    │
    ┌────┴────┐                                              │
    │         │                                              │
    ▼         ▼                                              ▼
┌────────┐ ┌──────────────────┐                    ┌──────────────────┐
│ AHR    │ │AgentMessageDetector│                    │ Session File     │
│ (replay)│ │(output_matchers)  │                    │ (~/.claude/...)  │
└────────┘ └──────────────────┘                    └──────────────────┘
                    │                                        │
                    ▼                                        ▼
           ┌──────────────────┐                    ┌──────────────────┐
           │ PTY-detected     │                    │ SessionFileWatcher│
           │ messages         │                    │ (session_watchers)│
           └──────────────────┘                    └──────────────────┘
                    │                                        │
                    └────────────────┬───────────────────────┘
                                     │
                                     ▼
                            ┌──────────────────┐
                            │ObservedEventTimeline│
                            │  (deduplicated)   │
                            └──────────────────┘
```

**How it works:**

- Agent runs in a PTY (pseudo-terminal) with its native terminal UI
- Agent Harbor captures PTY output for recording (AHR format)
- Two complementary approaches capture agent messages:
  1. **PTY Stream Processing** - Real-time parsing of terminal output via `AgentOutputMatcher`
  2. **Session File Monitoring** - Watch agent's native session file (JSONL) for structured data
- Command trace shim (`LD_PRELOAD`) captures subprocess launches - see [Command-Execution-Tracing.md](../../specs/Command-Execution-Tracing.md)
- Filesystem snapshots enable time-travel and session branching - see [Agent-Time-Travel.md](../../specs/Agent-Time-Travel.md)

**Agents using Native TUI Mode:**

- Claude Code
- Codex (OpenAI CLI)
- Goose
- OpenCode
- Gemini CLI
- Cursor CLI
- Grok Build
- MiniMax Code
- `agy` / AntiGravity
- And others...

**Challenges:**

- Terminal output includes ANSI escape codes, formatting, colors
- Output formats vary by agent and version
- Need agent-specific matchers to parse messages
- Session file formats and locations differ by agent

### Execution Mode Matrix

| Agent        | Primary Automated Mode | Native TUI Capture | ACP Launch Command | Notes                                                                          |
| ------------ | ---------------------- | ------------------ | ------------------ | ------------------------------------------------------------------------------ |
| Claude Code  | Native TUI / ACP       | Yes                | Claude ACP wrapper | Hooks can provide authoritative snapshot points                                |
| Codex        | Native TUI / ACP       | Yes                | Codex ACP wrapper  | Rollout JSONL watcher plus OpenAI-compatible request capture                   |
| Goose        | ACP                    | Yes                | `goose acp`        | JSONL session watcher remains available for native-session agreement           |
| OpenCode     | ACP                    | Yes                | `opencode acp`     | Multi-file session store and output matcher support native harnesses           |
| Grok Build   | ACP first              | Yes                | `grok agent stdio` | Native TUI uses Grok output matcher and `chat_history.jsonl` watcher           |
| MiniMax Code | ACP first              | Yes                | `mcode acp`        | `messages.jsonl` watcher and TUI output matcher; `ask_user` questionnaire card |
| AntiGravity  | Native TUI / ACP       | Yes                | `agy acp`          | GUI-based agent with local language_server backing                             |

## Event Capture Pipeline (Native TUI Mode)

### Component Overview

```
┌─────────────────────────────────────────────────────────────────────────┐
│                        ah-agents crate                                  │
├─────────────────────────────────────────────────────────────────────────┤
│                                                                         │
│  ┌──────────────────────────────────────────────────────────────────┐  │
│  │ output_matchers/                                                  │  │
│  │   mod.rs         - AgentOutputMatcher trait                      │  │
│  │   text_utils.rs  - ANSI stripping, MessageBuffer                 │  │
│  │   claude_code.rs - ClaudeCodeOutputMatcher                       │  │
│  │   codex.rs       - CodexOutputMatcher                            │  │
│  │   goose.rs       - GooseOutputMatcher                            │  │
│  │   opencode.rs    - OpenCodeOutputMatcher                         │  │
│  │   grok.rs        - GrokOutputMatcher                              │  │
│  │   agy.rs         - AntiGravityOutputMatcher                      │  │
│  └──────────────────────────────────────────────────────────────────┘  │
│                                                                         │
│  ┌──────────────────────────────────────────────────────────────────┐  │
│  │ session_watchers/                                                 │  │
│  │   mod.rs         - SessionFileWatcher trait, IncrementalJsonlParser│
│  │   claude_code.rs - ClaudeCodeSessionWatcher                      │  │
│  │   codex.rs       - CodexSessionWatcher                           │  │
│  │   goose.rs       - GooseSessionWatcher                           │  │
│  │   opencode.rs    - OpenCodeSessionWatcher                        │  │
│  │   grok.rs        - GrokSessionWatcher                             │  │
│  │   agy.rs         - AntiGravitySessionWatcher                     │  │
│  └──────────────────────────────────────────────────────────────────┘  │
│                                                                         │
│  ┌──────────────────────────────────────────────────────────────────┐  │
│  │ message_detector.rs        - AgentMessageDetector (PTY processing)│ │
│  │ message_detector_integration.rs - MessageAwareRecording wrapper  │  │
│  └──────────────────────────────────────────────────────────────────┘  │
│                                                                         │
└─────────────────────────────────────────────────────────────────────────┘
```

### AgentOutputMatcher Trait

The `AgentOutputMatcher` trait defines how to parse terminal output for each agent:

```rust
pub trait AgentOutputMatcher: Send + Sync {
    fn agent_type(&self) -> AgentType;

    // Tool detection - returns tool name if line starts a tool execution
    fn is_tool_start(&self, line_content: &str) -> Option<String>;
    fn is_tool_end(&self, line_content: &str, tool_name: &str) -> bool;

    // Snapshot indicator placement
    fn find_indicator_line(&self, terminal: &TerminalState,
        tool_start_line: LineIndex, snapshot_line: LineIndex) -> LineIndex;

    // Message detection
    fn is_agent_message(&self, line_content: &str) -> bool;
    fn extract_message_content(&self, line_content: &str) -> Option<String>;
    fn is_tool_output(&self, line_content: &str) -> bool;
}
```

**Agent-specific patterns:**

<!-- markdownlint-disable MD060 -->
<!-- Table uses Unicode symbols which confuse column alignment calculation -->

| Agent        | Message Indicator                        | Tool Output Indicator                      |
| ------------ | ---------------------------------------- | ------------------------------------------ |
| Claude Code  | Activity indicator: `⏺`                 | Prefixes: `✦`, `✓`, `✗`, indentation       |
| Codex        | Lines between `shell>` prompts           | Lines after prompts                        |
| Goose        | Lines outside `developer__*` blocks      | Indented tool output                       |
| OpenCode     | Conversational lines outside tool blocks | Tool cards and indented result blocks      |
| Grok Build   | Plain assistant text outside TUI chrome  | `◆` tool cards and `┃` detail/output lines |
| MiniMax Code | `●` lines                                | `└ • Running`/`└ • Ran` tool lines         |

<!-- markdownlint-enable MD060 -->

### SessionFileWatcher Trait

Monitors agent-native session files for structured message data:

```rust
#[async_trait]
pub trait SessionFileWatcher: Send + Sync {
    fn agent_type(&self) -> AgentType;
    fn session_path(&self) -> &Path;

    // Start watching - returns channel receiver for events
    async fn start(&mut self, start_from_end: bool)
        -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>>;

    async fn stop(&mut self) -> SessionWatcherResult<()>;
    fn is_running(&self) -> bool;
    fn current_offset(&self) -> u64;
}
```

Events are received via the channel returned by `start()`, not by calling a `next_event()` method.

**Session file locations:**

| Agent        | Session File Pattern                                                      |
| ------------ | ------------------------------------------------------------------------- |
| Claude Code  | `~/.claude/projects/<encoded-path>/<session-id>.jsonl`                    |
| Codex        | `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl`                 |
| Goose        | `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl`                     |
| OpenCode     | OpenCode data directory session JSON files                                |
| Grok Build   | `~/.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl`        |
| MiniMax Code | `~/.minimax/v2/sessions/YYYY/MM/DD/<time>-session_<b64id>/messages.jsonl` |
| AntiGravity  | `~/.antigravity/sessions/<session-id>.jsonl`                              |

### Event Types (SessionEntryType)

```rust
pub enum SessionEntryType {
    AgentMessage { content: String, is_thinking: bool },
    UserMessage { content: String },
    ToolUse { tool_name: String, tool_id: Option<String>, args: serde_json::Value },
    ToolResult { tool_id: String, content: String, is_error: bool },
    SessionHeader { session_id: String, cwd: String, metadata: serde_json::Value },
    Unknown { description: String },
}
```

### Deduplication

Both PTY parsing and session file watching may detect the same message. The `content_hash()` function creates fingerprints for deduplication:

```rust
pub fn content_hash(content: &str) -> String {
    // Normalize whitespace, strip ANSI codes, compute hash
}
```

## Command Execution Tracing

When agents execute tools that spawn subprocesses (shell commands, scripts, etc.), Agent Harbor captures these executions using the command trace shim:

```
┌─────────────────┐                    ┌──────────────────┐
│  Agent Process  │───── fork/exec ────►│  Child Process   │
│  (Claude Code)  │                     │  (git, npm, etc) │
└─────────────────┘                     └──────────────────┘
        │                                        │
        │ LD_PRELOAD                             │ LD_PRELOAD
        │ ah-command-trace-shim                  │ (inherited)
        ▼                                        ▼
┌─────────────────────────────────────────────────────────┐
│              ah-command-trace-server                     │
│  - CommandStart events (PID, argv, cwd, env)            │
│  - CommandChunk events (stdout/stderr attribution)       │
│  - Passthrough recorder mode for direct tool capture     │
└─────────────────────────────────────────────────────────┘
```

**Key features:**

- **Self-reporting shim**: Processes report themselves after exec, avoiding async-signal-safety issues
- **Passthrough recorder mode**: Direct agent-launched tools run under `ah agent record --passthrough` for byte-perfect capture
- **Stream attribution**: stdout/stderr bytes attributed to correct process via FD table tracking
- **Fail-open**: If tracing infrastructure unavailable, workload continues uninterrupted

See [Command-Execution-Tracing.md](../../specs/Command-Execution-Tracing.md) for full design rationale.

## Agent Time Travel and Filesystem Snapshots

Agent Harbor enables "time travel" - seeking to any point in a session and branching with a new instruction. This requires synchronizing terminal playback with filesystem state:

```
┌─────────────────────────────────────────────────────────┐
│                    Session Recording                     │
│  ──●────●────●────●────●────●────●────●──►              │
│    │    │    │    │    │    │    │    │                 │
│    ▼    ▼    ▼    ▼    ▼    ▼    ▼    ▼                 │
│   S1   S2   S3   S4   S5   S6   S7   S8  (FsSnapshots)  │
└─────────────────────────────────────────────────────────┘
                         │
                         │ User seeks to S4, branches
                         ▼
              ┌──────────────────────┐
              │   SessionBranch      │
              │   - Writable clone   │
              │   - Injected message │
              │   - New session      │
              └──────────────────────┘
```

**Components:**

- **SessionRecording**: Terminal I/O timeline (AHR format) for visual playback
- **SessionMoment**: Labeled points in the timeline (auto at tool boundaries, or manual)
- **FsSnapshot**: Filesystem snapshot associated with a SessionMoment
- **SessionBranch**: New session created from a snapshot with injected instruction

**Snapshot providers** (selected per host capabilities):

| Provider      | Platform      | CoW Support         | Notes                   |
| ------------- | ------------- | ------------------- | ----------------------- |
| ZFS           | Linux         | Native clones       | Instantaneous snapshots |
| Btrfs         | Linux         | Subvolume snapshots | Constant-time           |
| AgentHarborFS | macOS/Windows | FSKit/WinFsp        | User-space CoW overlay  |
| Git           | All           | Worktrees           | Universal fallback      |

See:

- [Agent-Time-Travel.md](../../specs/Agent-Time-Travel.md) - Full time travel specification
- [FS-Snapshots-Overview.md](../../specs/FS-Snapshots/FS-Snapshots-Overview.md) - Snapshot provider abstraction

## Testing Infrastructure

### "Mock Only the LLM" Architecture

E2E tests use real agents running against the LLM API Proxy, which serves deterministic responses from scenario files:

```
┌─────────────────┐      API calls       ┌──────────────────┐
│   Real Agent    │─────────────────────►│  LLM API Proxy   │
│ (Claude Code)   │◄─────────────────────│  (test-server)   │
└─────────────────┘    scenario response └──────────────────┘
        │                                        │
        │                                        │
        ▼                                        │
  Terminal Output                                │
  Session Files                                  │
        │                                        │
        ▼                                        │
┌─────────────────┐                    ┌──────────────────┐
│  Message        │                    │  Scenario File   │
│  Detectors      │                    │  (YAML)          │
└─────────────────┘                    └──────────────────┘
        │                                        │
        └────────────────┬───────────────────────┘
                         │
                         ▼
              ┌──────────────────────┐
              │ Assertion:           │
              │ detected == expected │
              └──────────────────────┘
```

### Scenario Files

Scenario files define the expected conversation flow:

```yaml
timeline:
  - llmResponse:
      - assistant:
          - [100, "I'll create a file for you."] # Expected message
  - agentToolUse:
      toolName: 'writeFile'
      args: { path: 'hello.py', content: 'print("hello")' }
  - llmResponse:
      - assistant:
          - [100, 'The file has been created successfully.']
```

The `llmResponse.assistant` blocks define the ground truth for expected agent messages.

### Test Infrastructure Components

Located in `tests/e2e-tests/acp-client-runs-scenario/`:

- **`orchestrator.rs`** - `TestOrchestrator` for proxy/agent lifecycle
- **`agent_launcher.rs`** - Agent availability detection and spawning
- **`proxy_handle.rs`** - Child-owned proxy startup and post-bind port discovery

### Running Tests

```bash
# Run all Rust tests
just test-rust

# Run specific test
just test-rust-single test_session_file_watcher_claude_code
```

## Adding Support for a New Agent

When integrating a new agent, you need to implement components at multiple levels:

### Phase 1: Research & Specification

1. Create agent spec in `specs/3rd-Party-Agents/<Agent-Name>.md`
2. Document session file location and format
3. Document credential storage and configuration
4. Document how to skip onboarding screens

### Phase 2: Core Integration

1. Implement `AgentExecutor` trait in `crates/ah-agents/src/<agent>.rs`
2. Wire into agent registry in `crates/ah-agents/src/lib.rs`
3. Add CLI integration in `crates/ah-cli/src/agent/start.rs`

### Phase 3: Native TUI Mode Support (M6-M8)

For agents running in Native TUI mode, implement:

1. **Output Matcher** (`output_matchers/<agent>.rs`)
   - Implement `AgentOutputMatcher` trait
   - Define message detection patterns
   - Handle ANSI escape codes

2. **Session Watcher** (`session_watchers/<agent>.rs`)
   - Implement `SessionFileWatcher` trait
   - Parse agent-specific JSONL format
   - Extract message content and tool calls

3. **E2E Tests**
   - Create scenario files for the agent
   - Test message detection against scenarios
   - Test session file parsing

### Tracking Progress with status.org Files

Use a status.org file to track integration progress:

```
specs/<Agent-Name>-Integration.status.org
```

See the [status.org template](how-to-add-support-for-new-agents.md#appendix-3-statusorg-milestone-template) for a complete milestone structure.

## References

### Agent Integration

- [How to Add Support for New Agents](../contributors/how-to-add-support-for-new-agents.md)
- [3rd Party Agent Description Template](../../specs/3rd-Party-Agents/3rd-Party-Agent-Description-Template.md)
- [Credentials Management](../../specs/Credentials-Management.md)

### Command Tracing & Time Travel

- [Command-Execution-Tracing.md](../../specs/Command-Execution-Tracing.md)
- [Agent-Time-Travel.md](../../specs/Agent-Time-Travel.md)
- [FS-Snapshots-Overview.md](../../specs/FS-Snapshots/FS-Snapshots-Overview.md)

### Testing

- [E2E Test Design](../../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md)
- [Scenario Format](../../specs/Scenario-Format.md)
