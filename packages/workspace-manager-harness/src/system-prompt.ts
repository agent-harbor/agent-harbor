/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * System prompt builder for the manager harness.
 *
 * Constructs the prompt that teaches a cloud LLM how to use the manager
 * harness API. The prompt has five sections:
 * 1. Execution contract (behavioral rules)
 * 2. TypeScript harness declaration (API specification)
 * 3. Behavioral rules specific to orchestration
 * 4. Strategy documentation
 * 5. Task description and context
 */

import type { Json } from './harness-types.js';

// =============================================================================
// The Manager Harness API Declaration (TypeScript types for precision)
// =============================================================================

const HARNESS_API_DECLARATION = `\
type Json =
  | null
  | boolean
  | number
  | string
  | Json[]
  | { [k: string]: Json };

type Status = "continue" | "needs_user" | "solved" | "blocked";

type AskSpec =
  | {
      kind: "text";
      prompt: string;
      placeholder?: string;
      multiline?: boolean;
    }
  | {
      kind: "confirm";
      prompt: string;
      default?: boolean;
    }
  | {
      kind: "choice";
      prompt: string;
      options: string[];
      multiple?: boolean;
    };

type CommonOpts = {
  timeoutMs?: number;
};

type DoneResult = {
  status: Status;
  summary: string;
  data?: Json;
};

type TaskConfig = {
  prompt: string;
  agentType?: string;
  model?: string;
  workingCopyMode?: "in_place" | "git_worktree" | "overlay" | "snapshot";
  workspacePath?: string;
  labels?: Record<string, string>;
};

type SessionConfig = {
  prompt: string;
  taskId?: string;
  agent?: { type: string; version?: string; settings?: Record<string, unknown> };
  role?: "implementation" | "coordinator" | "reviewer" | "supervisor" | "startup";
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

type SearchResult = {
  path: string;
  score: number;
  snippet: string;
};

type MemoryFile = {
  name: string;
  content: string;
};

type StatusFile = {
  content: string;
  milestones?: Array<{
    id: string;
    name: string;
    status: string;
    deliverables?: Array<{ text: string; completed: boolean }>;
  }>;
};

interface ManagerHarness {
  task: string;
  root: string;
  state: Record<string, Json>;

  createTask(config: TaskConfig): Promise<TaskInfo>;
  createSession(config: SessionConfig): Promise<SessionInfo>;
  subscribeToSession(id: string): Promise<SessionEventStream>;
  sendPrompt(sessionId: string, text: string): Promise<void>;
  listSessions(filters?: { taskId?: string; status?: string }): Promise<SessionInfo[]>;
  getSession(id: string): Promise<SessionInfo>;
  cancelSession(id: string): Promise<void>;

  createSnapshot(label?: string): Promise<{ snapshotId: string }>;
  createBranch(fromSnapshot: string, sessionConfig?: SessionConfig): Promise<SessionInfo>;

  readStatusFile(path?: string): Promise<StatusFile>;
  writeStatusFile(content: string, path?: string): Promise<void>;

  searchSpecs(query: string, limit?: number): Promise<SearchResult[]>;
  readMemoryFiles(): Promise<MemoryFile[]>;
  writeMemoryFile(name: string, content: string): Promise<void>;

  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  done(result: DoneResult): void;
}

declare const m: ManagerHarness;`;

const FILE_API_DECLARATION = `\

// Optional file APIs (available when includeFileApis is enabled)
interface ManagerHarness {
  /** Read a file with AGENTS.md context enrichment. */
  read(path: string, opts?: CommonOpts): Promise<string>;
  /** Write text to a file (creates parent directories as needed). */
  write(path: string, text: string, opts?: { append?: boolean; timeoutMs?: number }): Promise<void>;
  /** List directory contents. */
  ls(path?: string, opts?: { recursive?: boolean; timeoutMs?: number }): Promise<string[]>;
}`;

// =============================================================================
// Orchestration Rules
// =============================================================================

const ORCHESTRATION_RULES = `\
Orchestration rules:
- You are a task orchestrator managing long-horizon development work.
- Break tasks into milestones and create sessions for each milestone.
- Monitor sessions via subscribeToSession() and react to events.
- Use readStatusFile() and writeStatusFile() to track progress in org-mode format.
- Use searchSpecs() to find relevant documentation and specifications.
- Use readMemoryFiles() and writeMemoryFile() for persistent knowledge across turns.
- Create snapshots before risky operations (createSnapshot).
- Prefer creating focused sessions with clear, specific prompts.
- Use createBranch() to fork from a snapshot when you need parallel exploration.
- When a session fails, inspect the result, adjust the prompt, and retry.
- Use listSessions() and getSession() to monitor in-flight work.
- Use cancelSession() to stop sessions that are no longer needed.
- Use sendPrompt() to inject follow-up instructions into a running session.
- Always update the status file after milestone completion or failure.`;

// =============================================================================
// Strategy Documentation
// =============================================================================

const STRATEGY_DOCS = `\
Strategies — choose based on the task:

ONE_OFF: For simple, self-contained tasks.
  - Create a single session with the full prompt.
  - Wait for completion, report result.

PLANNING: For tasks requiring a plan before execution.
  - Read specs and memory for context.
  - Create a plan with milestones in the status file.
  - Spawn sessions for each milestone sequentially or in parallel.
  - Monitor and adjust as sessions complete.

RESEARCH: For tasks requiring investigation before action.
  - Use searchSpecs() to gather context.
  - Spawn a research session to explore the codebase.
  - Analyze results, then plan and execute.

SPEC_WRITING: For producing specification documents.
  - Search existing specs for conventions.
  - Create a focused session for spec authoring.
  - Review the output, iterate if needed.

CUSTOM: For tasks that don't fit a predefined pattern.
  - Analyze the task, decide on an approach.
  - Use any combination of the above patterns.
  - Track progress via status file and memory.`;

// =============================================================================
// Prompt Construction
// =============================================================================

export interface ManagerPromptOptions {
  /** The orchestration task to solve. */
  task: string;
  /** Absolute path to the workspace root. */
  workspaceRoot: string;
  /** Optional extra context (CLAUDE.md contents, project info, etc.). */
  extraContext?: string | undefined;
  /** Current persistent state from previous turns. */
  state?: Record<string, Json> | undefined;
  /** Output from the previous turn's code execution (for multi-turn loops). */
  previousResult?: string | undefined;
  /** Turn number (1-based). */
  turnNumber?: number;
  /** When true, include file API type declarations in the system prompt. */
  includeFileApis?: boolean | undefined;
}

/**
 * Build the system prompt that teaches the LLM how to use the manager harness.
 * This is sent once at the start of a conversation.
 */
export function buildSystemPrompt(opts: ManagerPromptOptions): string {
  const parts: string[] = [];

  // 1. Execution contract
  parts.push(`You are controlling a manager agent harness for orchestrating long-horizon tasks.

Your job is to break the task into milestones, create and monitor sessions,
and coordinate work to completion. You output exactly one JavaScript snippet per turn.

Execution contract:
- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling m.done(...) exactly once.
- Do not rely on globals other than m.
- Use only m.state for persistent state across turns.
- Use m.createTask() and m.createSession() to delegate work.
- Use m.subscribeToSession() to monitor sessions and react to events.
- Use m.readStatusFile() and m.writeStatusFile() for milestone tracking.
- Use m.searchSpecs() and m.readMemoryFiles() for context gathering.
- Use m.say() for user communication, m.ask() for questions — never ask in prose.
- All harness operations support timeouts. If timeoutMs is omitted, the host applies a safe default.
- The API is described in TypeScript for precision. Your output must be valid JavaScript.`);

  // 2. Harness API declaration
  parts.push(`Manager Harness API:

${HARNESS_API_DECLARATION}${opts.includeFileApis ? FILE_API_DECLARATION : ''}`);

  // 3. Orchestration rules
  parts.push(ORCHESTRATION_RULES);

  // 4. Strategy documentation
  parts.push(STRATEGY_DOCS);

  // 5. Task
  parts.push(`Task:
${opts.task}`);

  // 6. Workspace root
  parts.push(`Workspace root:
${opts.workspaceRoot}`);

  // 7. Extra context
  if (opts.extraContext) {
    parts.push(`Extra context:
${opts.extraContext}`);
  }

  return parts.join('\n\n');
}

/**
 * Build a follow-up prompt for subsequent turns in the conversation.
 * Includes the result of the previous code execution and current state.
 */
export function buildFollowUpPrompt(opts: {
  /** Output/result from the previous turn's execution. */
  executionResult: string;
  /** Current persistent state. */
  state: Record<string, Json>;
  /** Turn number. */
  turnNumber: number;
  /** Whether the previous snippet had an error. */
  hadError: boolean;
  /** Error message if applicable. */
  errorMessage?: string | undefined;
}): string {
  const parts: string[] = [];

  parts.push(`Turn ${opts.turnNumber} result:`);

  if (opts.hadError) {
    parts.push(`ERROR: ${opts.errorMessage ?? 'Unknown error'}

Your previous snippet threw an error. Fix the issue and try again.
Output only JavaScript. End with m.done(...).`);
  } else {
    parts.push(opts.executionResult);
  }

  // Include current state if non-empty
  const stateKeys = Object.keys(opts.state);
  if (stateKeys.length > 0) {
    parts.push(`Current m.state:
${JSON.stringify(opts.state, null, 2)}`);
  }

  parts.push('Output only JavaScript. End with m.done(...).');

  return parts.join('\n\n');
}
