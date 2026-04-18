/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * System prompt builder for the delegating harness.
 *
 * Constructs the prompt that teaches a cloud LLM how to use the delegating
 * harness API. The prompt has four sections:
 * 1. Execution contract (behavioral rules)
 * 2. TypeScript harness declaration (API specification)
 * 3. Behavioral rules (do/don't list)
 * 4. Task description and context
 */

import type { Json } from './harness-types.js';

// =============================================================================
// The Delegating Harness API Declaration (TypeScript types for precision)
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

type SubAgentConfig = {
  task: string;
  agentType?: string;
  model?: string;
  workingCopyMode?: "in_place" | "git_worktree" | "overlay";
  timeoutMs?: number;
  reportFunctions?: ReportFunctionDef[];
  expectedOutput?: Record<string, unknown>;
  labels?: Record<string, string>;
};

type ReportFunctionDef = {
  name: string;
  schema: Record<string, unknown>;
  description: string;
};

type SubAgentHandle = {
  id: string;
  status: SubAgentStatus;
  task: string;
};

type SubAgentStatus = "spawning" | "running" | "completed" | "failed" | "cancelled";

type SubAgentResult = {
  ok: boolean;
  result: DoneResult | null;
  reports: Record<string, Json[]>;
  error?: string;
  durationMs: number;
};

type SubAgentProgress = {
  status: SubAgentStatus;
  lastMessage?: string;
  turnsCompleted: number;
  reportsReceived: number;
};

interface DelegatingHarness {
  task: string;
  root: string;
  state: Record<string, Json>;

  spawnAgent(config: SubAgentConfig): Promise<SubAgentHandle>;
  waitForAgent(id: string, opts?: CommonOpts): Promise<SubAgentResult>;
  waitForAll(ids: string[], opts?: CommonOpts): Promise<Map<string, SubAgentResult>>;
  waitForAny(ids: string[], opts?: CommonOpts): Promise<{ id: string; result: SubAgentResult }>;
  getAgentStatus(id: string): Promise<SubAgentProgress>;
  cancelAgent(id: string): Promise<void>;

  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  done(result: DoneResult): void;
}

declare const d: DelegatingHarness;`;

const FILE_API_DECLARATION = `\

// Optional file APIs (available when includeFileApis is enabled)
interface DelegatingHarness {
  /** Read a file with AGENTS.md context enrichment. */
  read(path: string, opts?: CommonOpts): Promise<string>;
  /** Write text to a file (creates parent directories as needed). */
  write(path: string, text: string, opts?: { append?: boolean; timeoutMs?: number }): Promise<void>;
  /** List directory contents. */
  ls(path?: string, opts?: { recursive?: boolean; timeoutMs?: number }): Promise<string[]>;
}`;

// =============================================================================
// Prompt Construction
// =============================================================================

export interface DelegatingPromptOptions {
  /** The delegation task to solve. */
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
 * Build the system prompt that teaches the LLM how to use the delegating harness.
 * This is sent once at the start of a conversation.
 */
export function buildSystemPrompt(opts: DelegatingPromptOptions): string {
  const parts: string[] = [];

  // 1. Execution contract
  parts.push(`You are controlling a delegating agent harness.

Your job is to break the task into sub-tasks and coordinate sub-agents to solve them.
You output exactly one JavaScript snippet per turn.

Execution contract:
- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling d.done(...) exactly once.
- Do not rely on globals other than d.
- Use only d.state for persistent state across turns.
- Use d.spawnAgent() to delegate work to coding sub-agents.
- Use d.waitForAgent() or d.waitForAll() to collect results.
- Use d.say() for user communication, d.ask() for questions — never ask in prose.
- Sub-agents are independent — they don't share state with each other.
- Plan before delegating: break the task into independent sub-tasks.
- All harness operations support timeouts. If timeoutMs is omitted, the host applies a safe default.
- The API is described in TypeScript for precision. Your output must be valid JavaScript.`);

  // 2. Harness API declaration
  parts.push(`Delegating Harness API:

${HARNESS_API_DECLARATION}${opts.includeFileApis ? FILE_API_DECLARATION : ''}`);

  // 3. Task
  parts.push(`Task:
${opts.task}`);

  // 4. Workspace root
  parts.push(`Workspace root:
${opts.workspaceRoot}`);

  // 5. Extra context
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
Output only JavaScript. End with d.done(...).`);
  } else {
    parts.push(opts.executionResult);
  }

  // Include current state if non-empty
  const stateKeys = Object.keys(opts.state);
  if (stateKeys.length > 0) {
    parts.push(`Current d.state:
${JSON.stringify(opts.state, null, 2)}`);
  }

  parts.push('Output only JavaScript. End with d.done(...).');

  return parts.join('\n\n');
}
