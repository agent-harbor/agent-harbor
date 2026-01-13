/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// API types for the Agent Harbor REST service
// Note: Actual data is managed by LiveStore, these types are for reference

// Draft types (these should match the DraftContext definitions)
export interface DraftAgent {
  type: string;
  version: string;
  instances: number;
}

export interface DraftTask {
  id: string;
  prompt: string;
  repo: {
    mode: 'git' | 'upload' | 'none';
    url?: string;
    branch?: string;
  };
  agents: DraftAgent[];
  runtime: {
    type: 'devcontainer' | 'local' | 'disabled';
  };
  delivery: {
    mode: 'pr' | 'branch' | 'patch';
  };
  createdAt: string;
  updatedAt: string;
}

export interface DraftUpdate {
  prompt?: string;
  repo?: Partial<DraftTask['repo']>;
  agents?: DraftAgent[];
  runtime?: Partial<DraftTask['runtime']>;
  delivery?: Partial<DraftTask['delivery']>;
}

export interface Repository {
  mode: 'git' | 'upload' | 'none';
  url?: string;
  branch?: string;
  commit?: string;
}

export interface Runtime {
  type: 'devcontainer' | 'local' | 'disabled';
  devcontainerPath?: string;
  resources?: {
    cpu?: number;
    memoryMiB?: number;
  };
}

export interface Agent {
  type: string;
  version: string;
  settings?: Record<string, unknown>;
}

export interface Delivery {
  mode: 'pr' | 'branch' | 'patch';
  targetBranch?: string;
}

export interface OutputConfig {
  format: 'text' | 'basic-text' | 'json' | 'stream-json';
  flavor: 'native' | 'ah';
  nonInteractive?: boolean;
}

export interface CreateTaskRequest {
  tenantId?: string;
  projectId?: string;
  prompt: string;
  repo: Repository;
  runtime: Runtime;
  agent: Agent;
  delivery?: Delivery;
  output: OutputConfig;
  labels?: Record<string, string>;
  webhooks?: Array<{
    event: string;
    url: string;
  }>;
}

export interface CreateTaskResponse {
  session_ids: string[];
  status: string;
  links: {
    self: string;
    events: string;
    logs: string;
  };
}

export interface Session {
  id: string;
  tenantId?: string;
  projectId?: string;
  status:
    | 'queued'
    | 'provisioning'
    | 'running'
    | 'pausing'
    | 'paused'
    | 'resuming'
    | 'stopping'
    | 'stopped'
    | 'completed'
    | 'failed'
    | 'cancelled';
  createdAt: string;
  prompt: string;
  repo: Repository;
  runtime: Runtime;
  agent: Agent;
  delivery?: Delivery;
  labels?: Record<string, string>;
  links: {
    self: string;
    events: string;
    logs: string;
  };
}

export interface AgentType {
  type: string;
  versions: string[];
  settingsSchemaRef?: string;
}

export interface RuntimeType {
  type: string;
  images?: string[];
  paths?: string[];
  sandboxProfiles?: string[];
}

export interface RepositoryItem {
  id: string;
  name: string;
  branch: string;
  lastCommit: string;
  url?: string;
}

// Discriminated union for session events
export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent;

export interface StatusEvent {
  type: 'status';
  sessionId: string;
  status: string;
  ts: string;
}

export interface LogEvent {
  type: 'log';
  sessionId: string;
  level: string;
  message: string;
  ts: string;
}

export interface ProgressEvent {
  type: 'progress';
  sessionId: string;
  progress: number;
  stage: string;
  ts: string;
}

export interface ThinkingEvent {
  type: 'thinking';
  sessionId: string;
  thought: string;
  ts: string;
}

export interface ToolExecutionEvent {
  type: 'tool_execution';
  sessionId: string;
  tool_name: string;
  tool_args: Record<string, unknown>;
  tool_output?: string;
  tool_status?: string;
  last_line?: string;
  ts: string;
}

export interface FileEditEvent {
  type: 'file_edit';
  sessionId: string;
  file_path: string;
  lines_added?: number;
  lines_removed?: number;
  diff_preview?: string;
  ts: string;
}

export type SessionEventHandler = (event: SessionEvent) => void;

export interface ApiError {
  type: string;
  title: string;
  status: number;
  detail: string;
  errors?: Record<string, string[]>;
}
