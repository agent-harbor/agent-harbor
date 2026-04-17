/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Core type definitions for the cloud harness API.
 *
 * These types define the interface that cloud LLMs program against
 * when generating code snippets. The LLM sees these types in its
 * system prompt and produces JavaScript that uses the `h` global.
 */

// =============================================================================
// Primitive Types
// =============================================================================

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

export type Status = 'continue' | 'needs_user' | 'solved' | 'blocked';

// =============================================================================
// Operation Results
// =============================================================================

export interface RunResult {
  ok: boolean;
  exitCode: number | null;
  timedOut: boolean;
  stdout: string;
  stderr: string;
  durationMs: number;
}

export interface ProcStatus {
  running: boolean;
  exitCode: number | null;
  pid: number | null;
  timedOut?: boolean;
}

// =============================================================================
// User Interaction
// =============================================================================

export type AskSpec =
  | {
      kind: 'text';
      prompt: string;
      placeholder?: string;
      multiline?: boolean;
    }
  | {
      kind: 'confirm';
      prompt: string;
      default?: boolean;
    }
  | {
      kind: 'choice';
      prompt: string;
      options: string[];
      multiple?: boolean;
    };

// =============================================================================
// Operation Options
// =============================================================================

export interface CommonOpts {
  timeoutMs?: number;
}

export interface RunOpts extends CommonOpts {
  cwd?: string;
  env?: Record<string, string>;
  shell?: boolean;
  input?: string;
  onStdout?: (line: string) => void;
  onStderr?: (line: string) => void;
}

export interface StartOpts extends CommonOpts {
  cwd?: string;
  env?: Record<string, string>;
  shell?: boolean;
  onStdout?: (line: string) => void;
  onStderr?: (line: string) => void;
}

export interface WriteOpts extends CommonOpts {
  append?: boolean;
}

export interface LsOpts extends CommonOpts {
  recursive?: boolean;
}

// =============================================================================
// Results
// =============================================================================

export interface DoneResult {
  status: Status;
  summary: string;
  data?: Json;
}

// =============================================================================
// Process Handle
// =============================================================================

export interface ProcessHandle {
  id: string;
  write(text: string, opts?: CommonOpts): Promise<void>;
  wait(opts?: CommonOpts): Promise<RunResult>;
  stop(opts?: CommonOpts): Promise<void>;
  kill(opts?: CommonOpts): Promise<void>;
  status(opts?: CommonOpts): Promise<ProcStatus>;
}

// =============================================================================
// The Harness Interface
// =============================================================================

export interface Harness {
  /** The task description the agent is working on. */
  task: string;
  /** Absolute path to the workspace root. */
  root: string;
  /** Persistent state across turns. Only this survives between code snippets. */
  state: Record<string, Json>;

  // -- Commands --
  run(cmd: string | string[], opts?: RunOpts): Promise<RunResult>;
  start(cmd: string | string[], opts?: StartOpts): Promise<ProcessHandle>;

  // -- File I/O --
  read(path: string, opts?: CommonOpts): Promise<string>;
  write(path: string, text: string, opts?: WriteOpts): Promise<void>;
  ls(path?: string, opts?: LsOpts): Promise<string[]>;

  // -- User communication --
  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  // -- Turn termination --
  done(result: DoneResult): void;
}
