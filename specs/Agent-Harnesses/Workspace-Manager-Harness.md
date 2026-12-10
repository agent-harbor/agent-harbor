# Workspace Manager Harness Specification

## Overview

The workspace manager harness orchestrates long-horizon tasks via Agent Harbor's REST API. The LLM writes JavaScript that creates tasks and sessions, monitors progress via event streams, manages milestones through status files, queries the semantic index for relevant specs, and maintains persistent memory. It is a parallel alternative to the existing TypeScript loop driver -- both coexist and serve different use cases (the loop driver for simpler programmatic orchestration, the harness for LLM-driven adaptive orchestration).

- Package: `@agent-harbor/workspace-manager-harness`
- Global variable: `m`
- Interface: `ManagerHarness`
- Depends on: `@agent-harbor/coding-agent-harness` (re-exports shared types, uses `executeCode`)

## API

### Task and Session Types

```typescript
type TaskConfig = {
  prompt: string; // Task description/prompt
  agentType?: string; // e.g., "claude", "codex", "opencode"
  model?: string; // Model override
  workingCopyMode?: 'in_place' | 'git_worktree' | 'overlay' | 'snapshot';
  workspacePath?: string; // Workspace path override
  labels?: Record<string, string>; // Categorization labels
};

type SessionConfig = {
  prompt: string; // Session prompt
  taskId?: string; // Task ID to attach to
  agent?: { type: string; version?: string; settings?: Record<string, unknown> };
  role?: 'implementation' | 'coordinator' | 'reviewer' | 'supervisor' | 'startup';
  workingCopyMode?: string;
  labels?: Record<string, string>;
};

type TaskInfo = {
  id: string;
  sessionIds: string[];
  prompt: string;
  status: string;
};

type SessionInfo = {
  id: string;
  status: string;
  taskId?: string;
  prompt: string;
  role?: string;
  agent?: { type: string; version: string };
  startedAt?: string;
  endedAt?: string;
};
```

### Event Stream Types

```typescript
type SessionEvent = {
  type: string;
  [key: string]: unknown;
};

interface SessionEventStream {
  on(handler: (event: SessionEvent) => void): () => void;
  waitForStatus(status: string, opts?: CommonOpts): Promise<void>;
  waitForCompletion(opts?: CommonOpts): Promise<SessionInfo>;
  close(): void;
}
```

### Search, Memory, and Status Types

```typescript
type SearchResult = {
  path: string; // File path of the matching document
  score: number; // Relevance score
  snippet: string; // Snippet of matching content
};

type MemoryFile = {
  name: string; // File name
  content: string; // File content
};

type StatusFile = {
  content: string; // Raw org-mode content
  milestones?: Array<{
    id: string;
    name: string;
    status: string;
    deliverables?: Array<{ text: string; completed: boolean }>;
  }>;
};
```

### Manager Harness Interface

```typescript
interface ManagerHarness {
  task: string; // The high-level task
  root: string; // Workspace root
  state: Record<string, Json>; // Persistent state

  // Task/Session lifecycle (maps to REST API)
  createTask(config: TaskConfig): Promise<TaskInfo>;
  createSession(config: SessionConfig): Promise<SessionInfo>;
  subscribeToSession(id: string): Promise<SessionEventStream>;
  sendPrompt(sessionId: string, text: string): Promise<void>;
  listSessions(filters?: { taskId?: string; status?: string }): Promise<SessionInfo[]>;
  getSession(id: string): Promise<SessionInfo>;
  cancelSession(id: string): Promise<void>;

  // Workspace operations
  createSnapshot(label?: string): Promise<{ snapshotId: string }>;
  createBranch(fromSnapshot: string, sessionConfig?: SessionConfig): Promise<SessionInfo>;

  // Status/milestone file operations
  readStatusFile(path?: string): Promise<StatusFile>;
  writeStatusFile(content: string, path?: string): Promise<void>;

  // Semantic search and memory
  searchSpecs(query: string, limit?: number): Promise<SearchResult[]>;
  readMemoryFiles(): Promise<MemoryFile[]>;
  writeMemoryFile(name: string, content: string): Promise<void>;

  // Communication
  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  // Completion
  done(result: DoneResult): void;
}

declare const m: ManagerHarness;
```

## REST API Surface Mapping

The manager harness methods map to Agent Harbor's REST API:

| Harness Method           | REST Equivalent                       | Purpose                                              |
| ------------------------ | ------------------------------------- | ---------------------------------------------------- |
| `createTask(config)`     | `POST /tasks`                         | Create a new task with agent/model configuration     |
| `createSession(config)`  | `POST /sessions`                      | Create a session, optionally attached to a task      |
| `subscribeToSession(id)` | `GET /sessions/{id}/events` (SSE)     | Subscribe to live session events                     |
| `sendPrompt(id, text)`   | `POST /sessions/{id}/prompt`          | Inject follow-up instructions into a running session |
| `listSessions(filters?)` | `GET /sessions?taskId=...&status=...` | List sessions with optional filters                  |
| `getSession(id)`         | `GET /sessions/{id}`                  | Get session details and current status               |
| `cancelSession(id)`      | `DELETE /sessions/{id}`               | Cancel a running session                             |

The actual REST calls are made by host-provided callbacks, keeping the harness backend-agnostic.

## Workspace Operations

### createSnapshot

`m.createSnapshot(label?)` creates a point-in-time snapshot of the workspace. If the host does not provide a `createSnapshot` callback, a synthetic snapshot ID is returned based on timestamp and label.

### createBranch

`m.createBranch(fromSnapshot, sessionConfig?)` creates a new session branching from a snapshot. Internally it calls `createSession` with `workingCopyMode: "snapshot"` and a `fromSnapshot` label. This enables parallel exploration of different approaches from a known-good state.

## Status and Milestone File Operations

Status files use org-mode format and are stored at `.ah/status.org` by default.

- `m.readStatusFile(path?)` -- Reads the status file, returning raw content and optionally parsed milestones. Returns empty content if the file does not exist.
- `m.writeStatusFile(content, path?)` -- Writes org-mode content to the status file, creating parent directories as needed.

## Semantic Search and Memory

- `m.searchSpecs(query, limit?)` -- Queries the semantic index for relevant specification documents. Returns ranked results with file path, relevance score, and content snippet. Falls back to empty results if no search backend is configured.
- `m.readMemoryFiles()` -- Reads all `.md` files from `.ah/memory/`. Falls back to direct filesystem access if no callback is provided.
- `m.writeMemoryFile(name, content)` -- Writes a memory file to `.ah/memory/`. Falls back to direct filesystem access if no callback is provided.

Memory files persist knowledge across manager sessions, enabling the manager to recall past decisions, user preferences, and project context without relying on in-process state.

## Orchestration Event Emission

The `AcpServerEmitter` supports `harbor/orchestration_{kind}` custom events. The 10 orchestration event kinds correspond to key manager actions:

1. `task_created` -- A new task was created.
2. `session_created` -- A new session was created.
3. `session_subscribed` -- Subscribed to a session's event stream.
4. `prompt_sent` -- A follow-up prompt was injected into a session.
5. `session_cancelled` -- A session was cancelled.
6. `snapshot_created` -- A workspace snapshot was created.
7. `branch_created` -- A new branch/session was created from a snapshot.
8. `status_updated` -- The status file was written.
9. `spec_searched` -- The semantic index was queried.
10. `memory_written` -- A memory file was written.

## Strategy Documentation

The system prompt includes strategy documentation derived from the manager agent design (see [Manager Agent](../Manager-Agent.md)):

- **ONE_OFF**: For simple, self-contained tasks. Create a single session, wait for completion.
- **PLANNING**: For tasks requiring a plan. Read specs and memory, create milestones in the status file, spawn sessions for each milestone.
- **RESEARCH**: For tasks requiring investigation. Use `searchSpecs()` to gather context, spawn a research session, then plan and execute.
- **SPEC_WRITING**: For producing specification documents. Search existing specs for conventions, create a focused session, review and iterate.
- **CUSTOM**: For tasks that don't fit a predefined pattern. Combine patterns as needed, track via status file and memory.

## Relationship to the Existing Loop Driver

The workspace manager harness and the existing TypeScript loop driver are parallel alternatives:

- **Loop driver**: Programmatic orchestration with predetermined control flow. The TypeScript code decides the strategy and execution sequence.
- **Manager harness**: LLM-driven orchestration where the LLM adaptively decides what to do each turn based on results. More flexible for tasks requiring judgment and course correction.

Both can coexist in the same Agent Harbor deployment. The loop driver is suitable for well-understood workflows; the manager harness is suitable for novel or complex tasks where an LLM's judgment adds value.

## Optional File APIs

The base `ManagerHarness` interface does not include direct file operations beyond status and memory files. When `includeFileApis` is enabled by the host, `m.read()`, `m.write()`, and `m.ls()` become available for direct workspace file access.

## System Prompt Structure

The manager harness system prompt has five sections:

1. **Execution contract**: Output only JavaScript, end with `m.done()`, use `m.state` for persistence, use `m.createTask()`/`m.createSession()` for delegation, use `m.subscribeToSession()` for monitoring.
2. **TypeScript API declarations**: The complete `ManagerHarness` interface with all types.
3. **Orchestration rules**: Specific behavioral guidance -- break tasks into milestones, monitor sessions, use status files for tracking, create snapshots before risky operations, prefer focused session prompts, update status after milestone completion or failure.
4. **Strategy documentation**: The five strategy patterns (ONE_OFF, PLANNING, RESEARCH, SPEC_WRITING, CUSTOM).
5. **Task description and extra context**.

## Behavioral Rules

- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling `m.done(...)` exactly once.
- Do not rely on globals other than `m`.
- Use only `m.state` for persistent state across turns.
- Break tasks into milestones and create sessions for each milestone.
- Monitor sessions via `subscribeToSession()` and react to events.
- Use `readStatusFile()` and `writeStatusFile()` to track progress in org-mode format.
- Use `searchSpecs()` to find relevant documentation and specifications.
- Use `readMemoryFiles()` and `writeMemoryFile()` for persistent knowledge across turns.
- Create snapshots before risky operations.
- Prefer creating focused sessions with clear, specific prompts.
- When a session fails, inspect the result, adjust the prompt, and retry.
- Always update the status file after milestone completion or failure.

## Integration

The manager agent loop (`runManagerAgentLoop`) accepts all REST API callbacks as optional:

```typescript
interface ManagerAgentLoopConfig {
  task: string;
  workspaceRoot: string;
  extraContext?: string;
  maxTurns?: number; // Default: 50
  snippetTimeoutMs?: number;
  includeFileApis?: boolean; // Default: false. See Optional File APIs

  sendToLlm: (messages: LlmMessage[]) => Promise<string>;

  // REST API callbacks (all optional)
  createTask?: CreateTaskFn;
  createSession?: CreateSessionFn;
  subscribeToSession?: SubscribeToSessionFn;
  sendPrompt?: SendPromptFn;
  listSessions?: ListSessionsFn;
  getSession?: GetSessionFn;
  cancelSession?: CancelSessionFn;
  createSnapshot?: CreateSnapshotFn;
  searchSpecs?: SearchSpecsFn;
  readMemoryFiles?: ReadMemoryFilesFn;
  writeMemoryFile?: WriteMemoryFileFn;

  onSay?: SayCallback;
  onAsk?: AskCallback;
  onEvent?: (event: ManagerLoopEvent) => void;
}
```

All callbacks are optional because the harness can operate in degraded mode (e.g., without search or without snapshot support). Methods that lack their callback throw an error when called, providing clear feedback to the LLM.

`includeFileApis` is how the host enables the [Optional File APIs](#optional-file-apis): the loop passes it both to the `m` instance it builds for each turn, which then carries `read()`, `write()` and `ls()`, and to the system prompt, which then declares them. The two never disagree: the model is told about the file APIs exactly when its snippets can call them.

Code execution reuses `executeCode` from the coding agent harness package, with the `m` harness instance passed as the execution context global.

## Cross-References

- [Agent Harbor Harnesses -- Overview](Agent-Harbor-Harnesses.md)
- [Coding Agent Harness](Coding-Agent-Harness.md) -- Sessions created by the manager use this harness.
- [Delegating Agent Harness](Delegating-Agent-Harness.md)
- [Manager Agent](../Manager-Agent.md) -- The conceptual design that this harness implements.
- [Long-Horizon Task Execution](../Long-Horizon-Task-Execution.md) -- Strategy patterns.
- [Session Events Architecture](../Session-Events.md)
- [Semantic Index](../Semantic-Index.md)
- [Agent Memory](../Agent-Memory.md)
