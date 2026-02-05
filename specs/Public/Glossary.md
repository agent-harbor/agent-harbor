# Glossary

This glossary defines **canonical terminology** for Agent Harbor. Use these terms in
specs, API docs, and code comments to avoid ambiguity. When code uses legacy names,
refer to the canonical term and include the legacy name in parentheses.

## Execution & Events

**Tool Invocation**

- **Definition**: An LLM-initiated tool call (e.g., `fs/read`, `fs/write`, `web.run`).
- **Code**: `SessionEvent::ToolUse` / `SessionEvent::ToolResult` (core),
  `SessionToolUseEvent` / `SessionToolResultEvent` (REST contract).
- **UI**: Typically **Read**, **Edited**, **Deleted**, **Thought** cards depending on tool.
- **Notes**: “Tool” here is **LLM tool**, not a shell command.

**Shell Execution**

- **Definition**: A shell command launched via ACP `terminal/create` (may include a pipeline).
- **Code**: `SessionEvent::SandboxCommandStarted` / `SandboxCommandCompleted` (core).
- **UI**: **RAN** card.
- **Notes**: This is the canonical term for “sandbox command”, “terminal/create”, or
  “tool command” in UI discussions.

**Pipeline**

- **Definition**: A shell execution containing one or more pipe-separated commands.
- **Code**: `PipelineSegmentStatus` in core; `PipelineStage` in REST contract.
- **UI**: Colored per-segment labels in the **RAN** card title.

**Pipeline Segment**

- **Definition**: One command inside a shell pipeline (e.g., `grep` in `cat | grep | sort`).
- **Code**: `PipelineSegmentStatus` (core), `PipelineStage` (REST).
- **UI**: Individually colored segment label + output size in **RAN** title.

**Process Execution**

- **Definition**: A single OS process captured by the command-trace shim.
- **Code**: `SessionEvent::{CommandStart, CommandChunk, CommandEnd}` (core).
- **UI**: Typically **does not** create its own card; it augments the parent Shell Execution.

**Command Trace Event**

- **Definition**: Fine-grained process telemetry from the command-trace shim.
- **Code**: `CommandStart`, `CommandChunk`, `CommandEnd` (core).
- **UI**: Used for output metrics, stderr detection, and per-process status.

**Output Chunk**

- **Definition**: A byte slice from stdout/stderr emitted during a Process Execution.
- **Code**: `CommandChunk.data` with `is_stderr` flag.
- **UI**: Updates output metrics, stderr gutter, and “last line” preview.

**Log Event**

- **Definition**: A general log line not tied to a tool or shell execution.
- **Code**: `SessionEvent::Log` (core), `SessionLogEvent` (REST).
- **UI**: Not used for primary activity cards; may appear in debug logs.

## UI Concepts

**Activity Card**

- **Definition**: A full card in the timeline (TUI/WebUI) representing an event or group of events.
- **Examples**: **RAN**, **THOUGHT**, **READ**, **EDITED**, **DELETED**, **YOU WROTE**.

**Activity Row**

- **Definition**: A compact, fixed-height line used in the WebUI task list
  (three rows in the active task card).
- **Notes**: This is **not** a full card; it is a summary line only.

**Hero Card**

- **Definition**: The active, currently-running Activity Card that can dock when scrolling.
- **Notes**: Typically the latest Shell Execution or Thought.

## Identifiers

**Execution ID**

- **Definition**: A unique ID correlating start/stream/end for a Tool Invocation or Shell Execution.
- **Code**: `tool_execution_id` for tool calls, `execution_id` for shell and process events.
- **Notes**: Do not reuse the same ID across tool and shell domains.

## Mapping Table (Canonical → Code)

| Canonical Term    | Core Event(s)                                       | REST Event(s)                                         | UI Card |
| ----------------- | --------------------------------------------------- | ----------------------------------------------------- | ------- |
| Tool Invocation   | `ToolUse` / `ToolResult`                            | `ToolUse` / `ToolResult`                              | Depends |
| Shell Execution   | `SandboxCommandStarted` / `SandboxCommandCompleted` | (should map to) `ToolUse` / `ToolResult` with metrics | RAN     |
| Process Execution | `CommandStart` / `CommandChunk` / `CommandEnd`      | (not exposed today)                                   | Augment |
| Pipeline Segment  | `PipelineSegmentStatus`                             | `PipelineStage`                                       | RAN     |

## Usage Guidance

1. Prefer **Tool Invocation**, **Shell Execution**, **Process Execution** in specs and docs.
2. When referencing code, include legacy names in parentheses:
   - “Shell Execution (`SandboxCommandStarted/Completed`)”.
3. Use **Activity Card** for timeline cards; use **Activity Row** for WebUI list rows.
