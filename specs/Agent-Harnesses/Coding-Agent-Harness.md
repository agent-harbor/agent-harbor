# Coding Agent Harness Specification

## Overview

The coding agent harness is the foundational harness type. It provides a cloud LLM with direct access to file operations, shell commands, and process management through the `h` global. The LLM generates JavaScript code that reads files, edits them, runs tests, and manages long-running processes.

- Package: `@agent-harbor/coding-agent-harness`
- Global variable: `h`
- Interface: `Harness`

## API

### Type Definitions

```typescript
type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

type Status = 'continue' | 'needs_user' | 'solved' | 'blocked';

type RunResult = {
  ok: boolean;
  exitCode: number | null;
  timedOut: boolean;
  stdout: string;
  stderr: string;
  durationMs: number;
};

type ProcStatus = {
  running: boolean;
  exitCode: number | null;
  pid: number | null;
  timedOut?: boolean;
};

type AskSpec =
  | { kind: 'text'; prompt: string; placeholder?: string; multiline?: boolean }
  | { kind: 'confirm'; prompt: string; default?: boolean }
  | { kind: 'choice'; prompt: string; options: string[]; multiple?: boolean };

type CommonOpts = { timeoutMs?: number };
type RunOpts = CommonOpts & {
  cwd?: string;
  env?: Record<string, string>;
  shell?: boolean;
  input?: string;
};
type StartOpts = CommonOpts & { cwd?: string; env?: Record<string, string>; shell?: boolean };
type WriteOpts = CommonOpts & { append?: boolean };
type LsOpts = CommonOpts & { recursive?: boolean };

type DoneResult = { status: Status; summary: string; data?: Json };

interface ProcessHandle {
  id: string;
  write(text: string, opts?: CommonOpts): Promise<void>;
  wait(opts?: CommonOpts): Promise<RunResult>;
  stop(opts?: CommonOpts): Promise<void>;
  kill(opts?: CommonOpts): Promise<void>;
  status(opts?: CommonOpts): Promise<ProcStatus>;
}
```

### Harness Interface

```typescript
interface Harness {
  task: string; // The task description
  root: string; // Absolute path to workspace root
  state: Record<string, Json>; // Persistent state across turns

  // Shell commands
  run(cmd: string | string[], opts?: RunOpts): Promise<RunResult>;
  start(cmd: string | string[], opts?: StartOpts): Promise<ProcessHandle>;

  // File I/O
  read(path: string, opts?: CommonOpts): Promise<string>;
  write(path: string, text: string, opts?: WriteOpts): Promise<void>;
  ls(path?: string, opts?: LsOpts): Promise<string[]>;

  // User communication
  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  // Turn termination
  done(result: DoneResult): void;
}

declare const h: Harness;
```

## Execution Model

The LLM generates JavaScript that is executed in a `vm.Context` with `h` as the only non-builtin global. The execution context also provides standard JavaScript builtins (`JSON`, `Math`, `Date`, `RegExp`, `Array`, `Object`, `Map`, `Set`, `Promise`, `Buffer`, `URL`, `setTimeout`, `console`, etc.) but no Node.js module access (`require`, `import`, `fs`, `child_process` are unavailable).

Code is wrapped in an async IIFE to support top-level `await`:

```javascript
(async () => {
  // LLM-generated code here
})();
```

Markdown code fences are automatically stripped if the LLM includes them despite instructions not to.

## Agent Loop

The agent loop follows this sequence each turn:

1. **Prompt LLM**: Send the system prompt (first turn) or follow-up prompt (subsequent turns) containing execution results and current `h.state`.
2. **Execute code**: Run the returned JavaScript in the `vm.Context` with the harness instance.
3. **Check `h.done()`**: If `done()` was called with `status` other than `"continue"`, the loop terminates.
4. **Build follow-up**: Format the execution result (success/error/timeout, console output, done status) and send it back as context for the next turn.

Configuration:

```typescript
interface AgentLoopConfig {
  task: string;
  workspaceRoot: string;
  extraContext?: string;
  maxTurns?: number; // Default: 50
  snippetTimeoutMs?: number; // Default: 300,000 (5 minutes)
  sendToLlm: (messages: LlmMessage[]) => Promise<string>;
  onSay?: SayCallback;
  onAsk?: AskCallback;
  onEvent?: (event: LoopEvent) => void;
}
```

Loop events:

```typescript
type LoopEvent =
  | { kind: 'turn_start'; turn: number }
  | { kind: 'llm_request'; messages: LlmMessage[] }
  | { kind: 'llm_response'; response: string; durationMs: number }
  | { kind: 'code_executing'; code: string }
  | { kind: 'code_result'; result: ExecutionResult }
  | { kind: 'done'; result: DoneResult; totalTurns: number }
  | { kind: 'error'; message: string; turn: number }
  | { kind: 'max_turns_reached'; turn: number };
```

## System Prompt Structure

The system prompt has four sections:

1. **Execution contract**: Rules the LLM must follow -- output only JavaScript, no markdown, no prose, end every turn with `h.done()`, use only `h.state` for persistence, prefer inspecting before editing.
2. **TypeScript API declarations**: The complete `Harness` interface with all type definitions.
3. **Task description**: The user's task.
4. **Extra context**: Optional CLAUDE.md contents, project descriptions, workspace root path.

Follow-up prompts include: execution result (OK/ERROR/TIMED OUT), console output (truncated to 100 lines), `h.done()` status, and current `h.state`.

## Behavioral Rules

These rules are embedded in the system prompt:

- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling `h.done(...)` exactly once.
- Do not rely on globals other than `h`.
- Use only `h.state` for persistent state across turns.
- All harness operations support timeouts. If `timeoutMs` is omitted, the host applies a safe default. The host also enforces a maximum timeout and a hard timeout for the whole snippet.
- Do not assume any operation can run forever.
- Prefer inspecting and testing before editing.
- Use `h.ask(...)` for questions to the developer -- never ask in prose.
- The API is described in TypeScript for precision. Your output must be valid JavaScript.

## ACP LLM Adapter

The `AcpLlmAdapter` wraps a cloud LLM HTTP endpoint as a minimal ACP server over stdio. It reads line-delimited JSON-RPC requests from stdin and forwards prompts to the LLM via an HTTP proxy (default: `http://localhost:18081`).

Supported methods: `initialize`, `session/new`, `session/prompt`.

```typescript
interface AcpLlmAdapterConfig {
  llmEndpoint?: string; // Default: "http://localhost:18081"
  model?: string; // Default: "default"
}
```

## ACP Server Mode

The `AcpServerEmitter` emits JSON-RPC 2.0 notifications to stdout for consumption by TUI/WebUI:

- `session/update` with `agent_message_chunk` -- Text output from the harness.
- `session/update` with `agent_thought_chunk` -- Internal reasoning.
- `session/update` with `tool_call` -- Harness operations (`h.run`, `h.read`, etc.).
- `session/update` with `tool_call_update` -- Operation completion/failure.
- `session/update` with `harbor/sub_agent_{kind}` -- Sub-agent events (used by delegating harness).
- `session/update` with `harbor/delegation_{kind}` -- Delegation lifecycle events.
- `session/update` with `harbor/orchestration_{kind}` -- Orchestration events (used by manager harness).

## Security Model

- **Path restrictions**: File operations are confined to allowed roots (default: workspace root). Paths outside allowed roots throw an error.
- **Timeouts**: Individual operations have a default timeout (30s for file ops, 120s for commands) and a maximum timeout (5 minutes). The entire snippet has a hard timeout (default: 5 minutes).
- **Controlled globals**: The `vm.Context` exposes only the harness and standard JavaScript builtins. No Node.js module system access.
- **Not a security sandbox**: The restrictions exist to prevent accidental damage, not to sandbox adversarial code. The LLM is trusted to produce non-malicious code.
- **Process cleanup**: All child processes spawned via `h.start()` are killed on turn teardown.

## Cross-References

- [Agent Harbor Harnesses -- Overview](Agent-Harbor-Harnesses.md)
- [Delegating Agent Harness](Delegating-Agent-Harness.md)
- [Workspace Manager Harness](Workspace-Manager-Harness.md)
- [Session Events Architecture](../Session-Events.md)
