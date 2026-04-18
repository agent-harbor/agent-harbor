/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Core type definitions for the manager harness API.
 *
 * These types define the interface that cloud LLMs program against
 * when generating orchestration code. The LLM sees these types in its
 * system prompt and produces JavaScript that uses the `m` global.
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
// Task Configuration
// =============================================================================

export interface TaskConfig {
  /** Task description/prompt */
  prompt: string;
  /** Agent type (e.g., 'claude', 'codex', 'opencode') */
  agentType?: string | undefined;
  /** Model override */
  model?: string | undefined;
  /** Working copy mode */
  workingCopyMode?: 'in_place' | 'git_worktree' | 'overlay' | 'snapshot' | undefined;
  /** Workspace path override */
  workspacePath?: string | undefined;
  /** Labels */
  labels?: Record<string, string> | undefined;
}

// =============================================================================
// Session Configuration
// =============================================================================

export interface SessionConfig {
  /** Session prompt */
  prompt: string;
  /** Task ID to attach to */
  taskId?: string | undefined;
  /** Agent configuration */
  agent?:
    | { type: string; version?: string | undefined; settings?: Record<string, unknown> | undefined }
    | undefined;
  /** Role label */
  role?: 'implementation' | 'coordinator' | 'reviewer' | 'supervisor' | 'startup' | undefined;
  /** Working copy mode */
  workingCopyMode?: string | undefined;
  /** Labels */
  labels?: Record<string, string> | undefined;
}

// =============================================================================
// Task and Session Info
// =============================================================================

export interface TaskInfo {
  id: string;
  sessionIds: string[];
  prompt: string;
  status: string;
}

export interface SessionInfo {
  id: string;
  status: string;
  taskId?: string | undefined;
  prompt: string;
  role?: string | undefined;
  agent?: { type: string; version: string } | undefined;
  startedAt?: string | undefined;
  endedAt?: string | undefined;
}

// =============================================================================
// Session Events and Streaming
// =============================================================================

export interface SessionEvent {
  type: string;
  [key: string]: unknown;
}

export interface SessionEventStream {
  /** Subscribe to events, returns unsubscribe function */
  on(handler: (event: SessionEvent) => void): () => void;
  /** Wait for a specific status */
  waitForStatus(status: string, opts?: CommonOpts): Promise<void>;
  /** Wait for completion (completed | failed | cancelled) */
  waitForCompletion(opts?: CommonOpts): Promise<SessionInfo>;
  /** Close the subscription */
  close(): void;
}

// =============================================================================
// Search and Memory
// =============================================================================

export interface SearchResult {
  /** File path of the matching document */
  path: string;
  /** Relevance score */
  score: number;
  /** Snippet of matching content */
  snippet: string;
}

export interface MemoryFile {
  /** File name */
  name: string;
  /** File content */
  content: string;
}

// =============================================================================
// Status File
// =============================================================================

export interface StatusFile {
  /** Raw org-mode content */
  content: string;
  /** Parsed milestones (if available) */
  milestones?:
    | Array<{
        id: string;
        name: string;
        status: string;
        deliverables?: Array<{ text: string; completed: boolean }> | undefined;
      }>
    | undefined;
}

// =============================================================================
// The Manager Harness Interface
// =============================================================================

export interface ManagerHarness {
  /** The high-level task */
  task: string;
  /** Workspace root */
  root: string;
  /** Persistent state */
  state: Record<string, Json>;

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

  // Semantic search & memory
  searchSpecs(query: string, limit?: number): Promise<SearchResult[]>;
  readMemoryFiles(): Promise<MemoryFile[]>;
  writeMemoryFile(name: string, content: string): Promise<void>;

  // Communication
  say(text: string, opts?: CommonOpts): Promise<void>;
  ask(spec: AskSpec, opts?: CommonOpts): Promise<string | boolean | string[]>;

  // Optional file APIs (available when includeFileApis is true)
  read?(path: string, opts?: CommonOpts): Promise<string>;
  write?(path: string, text: string, opts?: WriteOpts): Promise<void>;
  ls?(path?: string, opts?: LsOpts): Promise<string[]>;

  // Completion
  done(result: DoneResult): void;
}
