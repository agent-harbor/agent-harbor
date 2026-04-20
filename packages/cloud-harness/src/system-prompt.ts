/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * System prompt builder for the cloud harness.
 *
 * Constructs the prompt that teaches a cloud LLM how to use the harness API.
 * The prompt has four sections:
 * 1. Execution contract (behavioral rules)
 * 2. TypeScript harness declaration (API specification)
 * 3. Behavioral rules (do/don't list)
 * 4. Task description and context
 */

import type { Json } from './harness-types.js';

// =============================================================================
// The Harness API Declaration (TypeScript types for precision)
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

type RunOpts = CommonOpts & {
  cwd?: string;
  env?: Record<string, string>;
  shell?: boolean;
  input?: string;
};

type StartOpts = CommonOpts & {
  cwd?: string;
  env?: Record<string, string>;
  shell?: boolean;
};

type WriteOpts = CommonOpts & {
  append?: boolean;
};

type LsOpts = CommonOpts & {
  recursive?: boolean;
};

type DoneResult = {
  status: Status;
  summary: string;
  data?: Json;
};

interface ProcessHandle {
  id: string;
  write(text: string, opts?: CommonOpts): Promise<void>;
  wait(opts?: CommonOpts): Promise<RunResult>;
  stop(opts?: CommonOpts): Promise<void>;
  kill(opts?: CommonOpts): Promise<void>;
  status(opts?: CommonOpts): Promise<ProcStatus>;
}

interface Harness {
  task: string;
  root: string;
  state: Record<string, Json>;

  run(cmd: string | string[], opts?: RunOpts): Promise<RunResult>;
  start(cmd: string | string[], opts?: StartOpts): Promise<ProcessHandle>;

  read(path: string, opts?: CommonOpts): Promise<string>;
  write(path: string, text: string, opts?: WriteOpts): Promise<void>;
  ls(path?: string, opts?: LsOpts): Promise<string[]>;

  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  done(result: DoneResult): void;
}

declare const h: Harness;`;

// =============================================================================
// Prompt Construction
// =============================================================================

export interface PromptOptions {
  /** The programming task to solve. */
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
}

/**
 * Build the system prompt that teaches the LLM how to use the harness.
 * This is sent once at the start of a conversation.
 */
export function buildSystemPrompt(opts: PromptOptions): string {
  const parts: string[] = [];

  // 1. Execution contract
  parts.push(`You are controlling a local Node.js coding harness.

Your job is to solve the task by outputting exactly one JavaScript snippet per turn.

Execution contract:
- Output only JavaScript. No markdown. No prose. No commentary.
- Top-level await is supported.
- End every turn by calling h.done(...) exactly once.
- Do not rely on globals other than h.
- Use only h.state for persistent state across turns.
- All harness operations support timeouts. If timeoutMs is omitted, the host applies a safe default. The host also enforces a maximum timeout and a hard timeout for the whole snippet.
- Do not assume any operation can run forever.
- Prefer inspecting and testing before editing.
- Use h.ask(...) for questions to the developer — never ask in prose.
- The API is described in TypeScript for precision. Your output must be valid JavaScript.`);

  // 2. Harness API declaration
  parts.push(`Harness API:

${HARNESS_API_DECLARATION}`);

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
Output only JavaScript. End with h.done(...).`);
  } else {
    parts.push(opts.executionResult);
  }

  // Include current state if non-empty
  const stateKeys = Object.keys(opts.state);
  if (stateKeys.length > 0) {
    parts.push(`Current h.state:
${JSON.stringify(opts.state, null, 2)}`);
  }

  parts.push('Output only JavaScript. End with h.done(...).');

  return parts.join('\n\n');
}
