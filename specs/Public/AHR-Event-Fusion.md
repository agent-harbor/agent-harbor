# AHR Event Fusion — Correlating Snapshots with Session Events

## Problem

Agent Harbor records sessions using multiple independent observers:

1. **PTY recorder** — captures terminal output byte-by-byte (`RecData`)
2. **Session file watcher** — parses the agent's native session file (JSONL)
   and emits `SessionFileEvent` entries (tool calls, messages, thinking)
3. **Snapshot daemon** — creates filesystem snapshots after tool executions
4. **LLM API proxy** — intercepts LLM API calls and extracts expected tool
   calls before the agent executes them
5. **Command trace shim** — intercepts process execution at the syscall level

These observers operate asynchronously. A single agent action (e.g., "write
a file") is observed at different times by different observers:

- The LLM proxy sees the tool_use response *before* execution
- The command trace shim sees the file write *during* execution
- The snapshot daemon captures the filesystem state *after* execution
- The session watcher sees the tool_result entry *after* the agent updates
  its session file (which may happen before or after the snapshot)

The AHR file must fuse these observations into a single coherent timeline
where each snapshot is precisely correlated with the session event that
triggered it.

## Why This Matters

The AHR file is the source of truth for session replay. When a user
navigates to a specific snapshot in the Task Details page, the UI must show:

1. The exact terminal output at that point (from PTY byte offset)
2. The exact conversation state (which messages/tool calls happened so far)
3. The snapshot indicator at the correct line in the terminal TUI

If the snapshot record and session events are not correctly correlated,
the UI would show a filesystem state that doesn't match the conversation
history — e.g., a file exists on disk but the tool call that created it
hasn't appeared in the session timeline yet (or vice versa).

## Design

### Lazy Snapshot Record Writing

`RecSnapshot` records are NOT written when the snapshot is taken. They are
written when the fusion layer can correlate the snapshot with the session
event that triggered it. This ensures:

- **No back-patching** — records are written once, in the correct timeline
  position. The AHR file is strictly append-only.
- **Streamable** — readers can process the AHR file sequentially without
  seeking backward.
- **Correct ordering** — the snapshot record appears at the right position
  relative to session events in the AHR timeline.

### Correlation Algorithm

The fusion layer maintains a small buffer of pending items from each source.
It waits until it can pair a snapshot with its corresponding session event.

#### Inputs

- **Expected events** from LLM proxy: `(event_index, tool_name, tool_use_id)`
  — arrives BEFORE the agent executes the tool
- **Snapshot notifications** from snapshot daemon: `(snapshot_id, pty_byte_offset)`
  — arrives AFTER the tool execution modifies the filesystem
- **Session file events** from watcher: `(entry_type, tool_use_id, content)`
  — arrives when the agent writes to its session file (timing varies)

#### Correlation Key

The primary correlation key is the **tool_use_id** — it appears in:

- The LLM proxy's `ExpectedEventData.tool_use_id`
- The session watcher's `SessionFileEvent` (for `ToolUse` and `ToolResult` entries)
- The snapshot daemon associates snapshots with expected events via
  `expected_event_idx`

For agents that don't use tool_use_id (or for events without one), the
fusion layer falls back to:

1. **Tool name + argument signature** — match by tool name and a hash of
   the arguments
2. **Timestamp proximity** — events within a configurable window (e.g., 2s)
   that share the same tool type are considered correlated

#### Two Orderings

When a tool executes, two things happen asynchronously:
1. A filesystem snapshot is created (capturing the side effect)
2. The session file is updated (recording the tool call/result)

These can arrive in either order:

**Case A: Session event arrives BEFORE snapshot**

```
Timeline:
  t1: LLM proxy → expected event (tool_use_id: "toolu_abc")
  t2: Session watcher → ToolResult for "toolu_abc" at PTY offset B₁
  t3: Snapshot daemon → snapshot S created

Fusion:
  At t2: Buffer the session event, note PTY offset B₁
  At t3: Match snapshot S with buffered session event via tool_use_id
         Write RecAgentEvent for the session event
         Write RecSnapshot with snapshot_id=S, anchor_byte=B₁
         (snapshot record appears AFTER the session event in AHR)
```

**Case B: Snapshot arrives BEFORE session event**

```
Timeline:
  t1: LLM proxy → expected event (tool_use_id: "toolu_abc")
  t2: Snapshot daemon → snapshot S created at PTY offset B₂
  t3: Session watcher → ToolResult for "toolu_abc"

Fusion:
  At t2: Buffer the snapshot, note PTY offset B₂
  At t3: Match session event with buffered snapshot via tool_use_id
         Write RecSnapshot with snapshot_id=S, anchor_byte=B₂
         Write RecAgentEvent for the session event
         (snapshot record appears BEFORE the session event in AHR)
```

In both cases, the snapshot record's `anchor_byte` precisely identifies
the terminal state at the time the correlation was established.

### Snapshot Indicator Positioning

The `RecSnapshot` record stores two pieces of positioning information:

1. **`anchor_byte`** (u64) — PTY byte offset that determines what's
   currently on screen in the terminal. Used for terminal state replay.

2. **`indicator_line`** (u32) — the line number in the terminal output
   where the snapshot indicator should be drawn. Computed by the fusion
   layer when writing the record, by examining the terminal state at
   `anchor_byte`.

The indicator line is computed by searching the terminal output around
`anchor_byte` for the visual boundary that corresponds to the tool
execution — e.g., the line showing "Running: npm test" or the tool
call's output header.

During TUI replay, the renderer draws a snapshot marker (e.g., a thin
horizontal line with the snapshot ID) at `indicator_line`. This is more
precise than computing it from `anchor_byte` alone because the fusion
layer has context about which event triggered the snapshot.

### Sub-Agent Detection via Session Files

Sub-agents (e.g., Claude Code's `Task` tool) are detected by the session
watcher, not the LLM proxy. The session file contains:

- A `tool_use` entry with `name: "Task"` and a unique `tool_use_id`
- Subsequent entries that belong to the sub-agent's conversation
  (identified by `parentUuid` threading or `isSidechain` flag)
- A `tool_result` entry with the matching `tool_use_id` when the
  sub-agent completes

The session watcher tracks active `Task` tool calls and emits:
- `SubAgentStart { sub_agent_id: tool_use_id, description }` when
  the `Task` tool_use is observed
- Inner events wrapped in `SubAgent { sub_agent_id, inner_event }`
  for entries within the sub-agent's conversation branch
- `SubAgentEnd { sub_agent_id, result }` when the matching
  `tool_result` arrives

This works for all agents that use a sub-agent tool:
- **Claude Code**: `Task` tool with `parentUuid` threading
- **Codex**: Nested `function_call` entries
- **Other agents**: Agent-specific sub-agent mechanisms (documented in
  `specs/Public/Third-Party-Agents/*.md`)

The sub-agent ID is the tool_use_id of the `Task` call, which is a
stable, unique identifier. Multiple parallel sub-agents each have
their own tool_use_id.

### Agent-Specific Considerations

| Agent | Session File Format | Tool Use ID Available | Sub-Agent Mechanism | Timing Characteristics |
|-------|--------------------|-----------------------|--------------------|----------------------|
| Claude Code | JSONL with `parentUuid` threading | Yes (`tool_use_id` on entries) | `Task` tool, `isSidechain` flag | Session file updated synchronously within same process |
| Codex | Rollout JSONL | Yes (`id` on function_call entries) | Nested function_call | Session file updated after tool completion |
| OpenCode | Multi-file JSON (1.1.x) | Yes (`tool_call_id` on tool messages) | None currently | Session files updated periodically |
| Goose | JSONL with `toolRequest`/`toolResponse` | Yes (`id` on toolRequest) | None currently | Session file updated per-turn |

All agents write tool_use_id in their session files, so the correlation
key is universally available. The timing of session file updates varies,
which is why the fusion layer must handle both orderings.

### Implementation Location

The fusion layer should be implemented in the **passthrough recorder**
(`crates/ah-recorder/src/passthrough_recorder.rs`) because it already:

- Owns the AHR writer (writes `RecData`, `RecSnapshot` records)
- Receives snapshot notifications from the snapshot daemon
- Has access to the PTY byte stream for offset tracking
- Runs in the same process as the session watcher

The recorder would gain a new component: `EventFusionBuffer` that:

1. Receives expected events from the LLM proxy notification socket
2. Receives session file events from the session watcher
3. Receives snapshot creation notifications
4. Correlates them using tool_use_id (or fallback keys)
5. Writes `RecSnapshot` and `RecAgentEvent` records to the AHR writer
   in the correct order

### Testing Strategy

The fusion algorithm should be tested at three levels:

1. **Unit tests** for the `EventFusionBuffer`:
   - Both orderings (session event before/after snapshot)
   - Parallel sub-agents with interleaved events
   - Missing correlation (event without snapshot, snapshot without event)
   - Timeout behavior (event never arrives)

2. **Integration tests** with mock sources:
   - Feed events from simulated LLM proxy, session watcher, and snapshot
     daemon at controlled timestamps
   - Verify the AHR file contains records in the correct order
   - Verify snapshot anchor_byte and indicator_line values

3. **E2E tests** with real agents:
   - Run Claude Code / Codex through a scenario with sub-agents
   - Verify the AHR file has correlated snapshots
   - Verify the paginated events API returns sub-agent events correctly
   - Verify replay to a specific snapshot shows the correct session state

## References

- `crates/ah-recorder/src/format.rs` — AHR binary format (RecSnapshot, RecAgentEvent)
- `crates/ah-recorder/src/passthrough_recorder.rs` — recorder that would host the fusion layer
- `crates/ah-agents/src/session_watchers/` — per-agent session file parsers
- `crates/llm-api-proxy/src/notification_socket.rs` — expected event protocol
- `crates/ah-core/src/observed_events.rs` — ObservedEventTimeline (target of fusion output)
- `specs/Public/Third-Party-Agents/*.md` — agent-specific session file formats
