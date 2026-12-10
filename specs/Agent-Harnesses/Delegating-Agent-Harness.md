# Delegating Agent Harness Specification

## Overview

The delegating agent harness provides a coordination layer where an LLM spawns, monitors, and collects results from multiple coding sub-agents. Rather than directly manipulating files, the LLM writes JavaScript that delegates work to independent sub-agents via the `d` global. Each sub-agent runs in its own session with its own coding harness instance.

- Package: `@agent-harbor/delegating-agent-harness`
- Global variable: `d`
- Interface: `DelegatingHarness`
- Depends on: `@agent-harbor/coding-agent-harness` (re-exports shared types, uses `executeCode`)

## API

### Sub-Agent Types

```typescript
type SubAgentConfig = {
  task: string; // Task description for the sub-agent
  agentType?: string; // Agent type (default: "cloud-harness")
  model?: string; // Model override
  workingCopyMode?: 'in_place' | 'git_worktree' | 'overlay'; // Workspace isolation mode
  timeoutMs?: number; // Maximum execution time
  reportFunctions?: ReportFunctionDef[]; // Custom reporting functions
  expectedOutput?: Record<string, unknown>; // JSON Schema for output validation
  labels?: Record<string, string>; // Categorization labels
};

type ReportFunctionDef = {
  name: string; // Function name, exposed as h.report.<name>() in sub-agent
  schema: Record<string, unknown>; // JSON Schema describing the arguments
  description: string; // Description shown to the sub-agent LLM
};

type SubAgentStatus = 'spawning' | 'running' | 'completed' | 'failed' | 'cancelled';

type SubAgentHandle = {
  id: string; // Unique sub-agent session ID
  status: SubAgentStatus; // Current status at spawn time
  task: string; // Task assigned to this sub-agent
};

type SubAgentResult = {
  ok: boolean; // Whether the sub-agent completed successfully
  result: DoneResult | null; // The DoneResult from the sub-agent's h.done() call
  reports: Record<string, Json[]>; // Reports received via custom report functions
  error?: string; // Error message if failed
  durationMs: number; // Execution duration
};

type SubAgentProgress = {
  status: SubAgentStatus; // Current status
  lastMessage?: string; // Last status message from the sub-agent
  turnsCompleted: number; // Number of turns completed
  reportsReceived: number; // Number of reports received so far
};
```

### Delegating Harness Interface

```typescript
interface DelegatingHarness {
  task: string; // The overall task description
  root: string; // Workspace root
  state: Record<string, Json>; // Persistent state across delegation turns

  // Sub-agent management
  spawnAgent(config: SubAgentConfig): Promise<SubAgentHandle>;
  waitForAgent(id: string, opts?: CommonOpts): Promise<SubAgentResult>;
  waitForAll(ids: string[], opts?: CommonOpts): Promise<Map<string, SubAgentResult>>;
  waitForAny(ids: string[], opts?: CommonOpts): Promise<{ id: string; result: SubAgentResult }>;
  getAgentStatus(id: string): Promise<SubAgentProgress>;
  cancelAgent(id: string): Promise<void>;

  // Communication
  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  // Delegation completion
  done(result: DoneResult): void;
}

declare const d: DelegatingHarness;
```

## Sub-Agent Management

### Spawning

`d.spawnAgent(config)` creates a new sub-agent session via the host's `createSession` callback. The sub-agent begins execution immediately. The returned `SubAgentHandle` contains the session ID used for all subsequent operations.

### Waiting

- `d.waitForAgent(id)` -- Blocks until the specified sub-agent reaches a terminal state (`completed`, `failed`, or `cancelled`). Returns immediately if already terminal. Default timeout: 10 minutes, maximum: 30 minutes.
- `d.waitForAll(ids)` -- Waits for all specified sub-agents to complete. Returns a `Map<string, SubAgentResult>`.
- `d.waitForAny(ids)` -- Returns as soon as any one of the specified sub-agents completes. Returns `{ id, result }`.

### Monitoring and Cancellation

- `d.getAgentStatus(id)` -- Returns current progress without blocking (status, last message, turns completed, reports received).
- `d.cancelAgent(id)` -- Cancels the sub-agent session via the host callback and unsubscribes from its events. Notifies any pending waiters.

## Report Function Injection

The parent LLM can define custom reporting functions via `reportFunctions` in `SubAgentConfig`. Each `ReportFunctionDef` specifies:

- `name`: The function name, exposed as `h.report.<name>()` in the sub-agent's harness.
- `schema`: A JSON Schema describing the expected arguments.
- `description`: Documentation injected into the sub-agent's system prompt.

Reports are collected by the delegating harness and available in `SubAgentResult.reports` as `Record<string, Json[]>` (function name to array of report payloads).

## Sub-Agent Event Propagation

The delegating harness subscribes to each sub-agent's SSE event stream. Events are processed internally to update agent tracking state:

- `status` events update `lastMessage`.
- `turn_complete` events increment `turnsCompleted`.
- `report` events accumulate in the agent's `reports` map.
- `done` events mark the agent as `completed` and notify waiters.
- `error` events mark the agent as `failed` and notify waiters.

### Server-Side Fan-Out

Sub-agent events are automatically forwarded to the parent session via `parentSessionId`. This is handled server-side -- the delegating harness does not need to manually re-emit events. Any ACP client subscribed to the parent session sees all nested sub-agent activity.

The `AcpServerEmitter` (from the coding harness package) also supports explicit emission of `harbor/sub_agent_{kind}` and `harbor/delegation_{kind}` custom events for cases where the host needs to emit additional context.

## Optional File APIs

The base `DelegatingHarness` interface does not include file operations. When `includeFileApis` is enabled by the host, `d.read()`, `d.write()`, and `d.ls()` become available with the same signatures as the coding harness. This allows the delegating LLM to inspect the workspace directly when needed.

## System Prompt Structure

The delegating harness system prompt has the same four-section structure as the coding harness:

1. **Execution contract**: Output only JavaScript, end with `d.done()`, use `d.state` for persistence, plan before delegating, sub-agents are independent and don't share state.
2. **TypeScript API declarations**: The complete `DelegatingHarness` interface with all sub-agent types.
3. **Task description**: The delegation task.
4. **Extra context**: Optional project context and workspace root.

Key differences from the coding harness prompt:

- Instructs the LLM to "break the task into sub-tasks and coordinate sub-agents."
- Emphasizes that sub-agents are independent and don't share state.
- Directs the LLM to use `d.spawnAgent()` for delegation and `d.waitForAgent()`/`d.waitForAll()` to collect results.

## Behavioral Rules

- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling `d.done(...)` exactly once.
- Do not rely on globals other than `d`.
- Use only `d.state` for persistent state across turns.
- Use `d.spawnAgent()` to delegate work to coding sub-agents.
- Use `d.waitForAgent()` or `d.waitForAll()` to collect results.
- Use `d.say()` for user communication, `d.ask()` for questions -- never ask in prose.
- Sub-agents are independent -- they don't share state with each other.
- Plan before delegating: break the task into independent sub-tasks.
- All harness operations support timeouts.

## Integration

The delegating agent loop (`runDelegatingAgentLoop`) mirrors the coding agent loop but requires three additional host callbacks:

```typescript
interface DelegatingAgentLoopConfig {
  // ... same fields as AgentLoopConfig ...

  createSession: CreateSessionFn; // Create a sub-agent session
  subscribeToSession: SubscribeToSessionFn; // Subscribe to session events
  cancelSession: CancelSessionFn; // Cancel a session

  includeFileApis?: boolean; // Default: false. See Optional File APIs
}
```

The host provides these callbacks to integrate with Agent Harbor's REST API or any other session management backend. The harness itself is backend-agnostic.

`includeFileApis` is how the host enables the [Optional File APIs](#optional-file-apis): the loop passes it both to the `d` instance it builds for each turn, which then carries `read()`, `write()` and `ls()`, and to the system prompt, which then declares them. The two never disagree: the model is told about the file APIs exactly when its snippets can call them.

Code execution reuses `executeCode` from the coding agent harness package, with the `d` harness instance passed as the execution context global.

## Cross-References

- [Agent Harbor Harnesses -- Overview](Agent-Harbor-Harnesses.md)
- [Coding Agent Harness](Coding-Agent-Harness.md) -- Sub-agents use this harness type.
- [Workspace Manager Harness](Workspace-Manager-Harness.md)
- [Session Events Architecture](../Session-Events.md)
