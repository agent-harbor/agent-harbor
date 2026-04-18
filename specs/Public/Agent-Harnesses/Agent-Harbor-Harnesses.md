# Agent Harbor Harnesses -- Overview

## What Harnesses Are

Harnesses are TypeScript runtime environments that let cloud LLMs (or any ACP-compatible agent) drive coding tasks by generating JavaScript code against a typed API. Rather than using traditional tool-use protocols with individual function calls, the LLM produces complete JavaScript snippets that execute against a harness object exposed as a single global variable. The harness provides the execution substrate -- file I/O, process management, sub-agent coordination, or REST API orchestration -- while the LLM provides the logic.

Each harness follows the same execution model:

1. Build a system prompt containing TypeScript type declarations, behavioral rules, and the task description.
2. Send the prompt to a cloud LLM.
3. Extract and execute the returned JavaScript in a `vm.Context` with the harness global.
4. If the LLM called `done()` with a terminal status, stop. Otherwise, send the execution result back as context and repeat.

## Three Harness Types

### Coding Agent Harness (`h.*`)

Direct file operations, shell commands, and process management. The LLM writes code that reads files, edits them, runs tests, and manages long-running processes. File APIs are always included.

- Global: `h` (instance of `Harness`)
- Package: `@agent-harbor/coding-agent-harness`
- See: [Coding Agent Harness Specification](Coding-Agent-Harness.md)

### Delegating Agent Harness (`d.*`)

Coordinates multiple sub-agents. The LLM writes code that spawns sub-agents with specific tasks, waits for results, and collects reports. File APIs are optional (available when `includeFileApis` is true).

- Global: `d` (instance of `DelegatingHarness`)
- Package: `@agent-harbor/delegating-agent-harness`
- See: [Delegating Agent Harness Specification](Delegating-Agent-Harness.md)

### Workspace Manager Harness (`m.*`)

Orchestrates long-horizon tasks via Agent Harbor's REST API. The LLM writes code that creates tasks and sessions, monitors progress, manages milestones, queries the semantic index, and maintains persistent memory. File APIs are optional. This is a parallel alternative to the existing TypeScript loop driver -- both coexist and serve different use cases.

- Global: `m` (instance of `ManagerHarness`)
- Package: `@agent-harbor/workspace-manager-harness`
- See: [Workspace Manager Harness Specification](Workspace-Manager-Harness.md)

## ACP Hybrid Mode

Each harness operates as both an ACP client and an ACP server simultaneously:

- **ACP client**: The harness connects upstream to an LLM via the ACP LLM adapter, which wraps cloud LLM HTTP endpoints as a minimal ACP server over stdio (supporting `initialize`, `session/new`, and `session/prompt` methods).
- **ACP server**: The harness emits JSON-RPC 2.0 notifications to stdout following the ACP `session/update` protocol. This makes harness output consumable by any standard ACP client -- TUI, WebUI, or another harness.

This dual role means any ACP agent can drive any harness, and the harness output is consumable by standard ACP clients without special integration.

## Shared File APIs

When file APIs are enabled (always for the coding harness, optional for delegating and manager), the harness provides:

- `read(path)` -- Read file contents with path restriction enforcement.
- `write(path, text, opts?)` -- Write or append to files, auto-creating parent directories.
- `ls(path?, opts?)` -- List directory contents, optionally recursive.

All file operations enforce path restrictions (confined to allowed roots, typically the workspace directory). Paths are resolved relative to the workspace root.

Future enhancements include AGENTS.md context enrichment, frontmatter-based guide injection, and context deduplication tracking via ContextFiles events.

## System Prompt Architecture

Every harness constructs its system prompt from three layers:

1. **TypeScript type declarations**: The full API surface described in TypeScript for precision. The LLM sees exact type signatures and produces JavaScript that conforms to them.
2. **Behavioral rules**: An execution contract specifying what the LLM must and must not do (e.g., "output only JavaScript", "end every turn with `done()`", "do not rely on globals other than the harness").
3. **Task description**: The user's task plus any extra context (project descriptions, CLAUDE.md contents, workspace root path).

The manager harness adds two additional prompt sections: orchestration rules and strategy documentation.

## Event Types

Harnesses emit events for observability and UI integration. Events fall into several categories:

- **Loop events**: `turn_start`, `llm_request`, `llm_response`, `code_executing`, `code_result`, `done`, `error`, `max_turns_reached`. Common to all three harnesses.
- **ACP server events**: `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`. Emitted via the `AcpServerEmitter`.
- **SubAgent events**: `harbor/sub_agent_{kind}` -- Wraps child session events for the delegating harness.
- **Delegation events**: `harbor/delegation_{kind}` -- Lifecycle events for delegation operations.
- **Orchestration events**: `harbor/orchestration_{kind}` -- REST API action events for the manager harness.
- **ContextFiles events**: Track which files have been read/written for context deduplication (planned).

## Server-Side Event Fan-Out

Child session events automatically propagate to parent sessions. When a delegating or manager harness spawns sub-agents, the sub-agent's SSE events are forwarded to the parent session via `parentSessionId`. This enables recursive event visibility -- a TUI or WebUI connected to the top-level session sees activity from all nested sub-agents.

## Cross-References

- [Session Events Architecture](../Session-Events.md) -- Unified event bus for all agent types.
- [Manager Agent](../Manager-Agent.md) -- The manager agent concept that the workspace manager harness implements.
- [Long-Horizon Task Execution](../Long-Horizon-Task-Execution.md) -- Strategy patterns used by the manager harness.
- [ACP Specification](../ACP.md) -- The Agent Communication Protocol that harnesses implement.
