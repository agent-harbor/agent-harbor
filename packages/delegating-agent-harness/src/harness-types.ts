/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Core type definitions for the delegating harness API.
 *
 * These types define the interface that cloud LLMs program against
 * when generating delegation code. The LLM sees these types in its
 * system prompt and produces JavaScript that uses the `d` global.
 */

// =============================================================================
// Re-exported Shared Types
// =============================================================================

import type {
  Json,
  Status,
  DoneResult,
  AskSpec,
  CommonOpts,
  WriteOpts,
  LsOpts,
} from '@agent-harbor/coding-agent-harness';
export type { Json, Status, DoneResult, AskSpec, CommonOpts, WriteOpts, LsOpts };

// =============================================================================
// Sub-Agent Configuration
// =============================================================================

export interface SubAgentConfig {
  /** Task description for the sub-agent */
  task: string;
  /** Agent type to use (defaults to 'cloud-harness') */
  agentType?: string | undefined;
  /** Model override */
  model?: string | undefined;
  /** Working copy mode for sub-agent workspace */
  workingCopyMode?: 'in_place' | 'git_worktree' | 'overlay' | undefined;
  /** Maximum execution time in ms */
  timeoutMs?: number | undefined;
  /** Custom report functions to inject into the sub-agent's harness */
  reportFunctions?: ReportFunctionDef[] | undefined;
  /** Expected output schema (JSON Schema) for validation */
  expectedOutput?: Record<string, unknown> | undefined;
  /** Labels for categorization */
  labels?: Record<string, string> | undefined;
}

export interface ReportFunctionDef {
  /** Function name, exposed as h.report.<name>() in the sub-agent */
  name: string;
  /** JSON Schema describing the arguments */
  schema: Record<string, unknown>;
  /** Description shown to the sub-agent LLM */
  description: string;
}

// =============================================================================
// Sub-Agent Status and Results
// =============================================================================

export type SubAgentStatus = 'spawning' | 'running' | 'completed' | 'failed' | 'cancelled';

export interface SubAgentHandle {
  /** Unique sub-agent session ID */
  id: string;
  /** Current status */
  status: SubAgentStatus;
  /** Task assigned to this sub-agent */
  task: string;
}

export interface SubAgentResult {
  /** Whether the sub-agent completed successfully */
  ok: boolean;
  /** The DoneResult from the sub-agent's h.done() call */
  result: DoneResult | null;
  /** Reports received via custom report functions */
  reports: Record<string, Json[]>;
  /** Error message if failed */
  error?: string | undefined;
  /** Execution duration in ms */
  durationMs: number;
}

export interface SubAgentProgress {
  /** Current status */
  status: SubAgentStatus;
  /** Last status message from the sub-agent */
  lastMessage?: string | undefined;
  /** Number of turns completed */
  turnsCompleted: number;
  /** Number of reports received so far */
  reportsReceived: number;
}

// =============================================================================
// The Delegating Harness Interface
// =============================================================================

export interface DelegatingHarness {
  /** The overall task description */
  task: string;
  /** Workspace root */
  root: string;
  /** Persistent state across delegation turns */
  state: Record<string, Json>;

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

  // Optional file APIs (available when includeFileApis is true)
  read?(path: string, opts?: CommonOpts): Promise<string>;
  write?(path: string, text: string, opts?: WriteOpts): Promise<void>;
  ls?(path?: string, opts?: LsOpts): Promise<string[]>;

  // Delegation completion
  done(result: DoneResult): void;
}
