/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Core type definitions for the Agent Harbor REST API.
 *
 * These types represent the data structures used in API requests and responses,
 * providing a type-safe interface for interacting with Agent Harbor.
 *
 * @see https://agent-harbor.com/docs/api
 */

// =============================================================================
// Configuration Types
// =============================================================================

/**
 * Repository configuration for task creation.
 *
 * Specifies where the code repository is located and how to access it.
 */
export interface Repository {
  /** How the repository should be provided */
  mode: 'git' | 'upload' | 'none';
  /** Git repository URL (required for 'git' mode) */
  url?: string;
  /** Branch name to check out */
  branch?: string;
  /** Specific commit SHA to check out */
  commit?: string;
}

/**
 * Runtime configuration for task execution.
 *
 * Specifies the execution environment for the agent.
 */
export interface Runtime {
  /** Type of runtime environment */
  type: 'devcontainer' | 'local' | 'disabled';
  /** Path to devcontainer.json (for 'devcontainer' type) */
  devcontainerPath?: string;
  /** Resource constraints for the runtime */
  resources?: {
    /** Number of CPUs to allocate */
    cpu?: number;
    /** Memory limit in MiB */
    memoryMiB?: number;
  };
}

/**
 * Agent configuration for task execution.
 *
 * Specifies which AI agent to use and how to configure it.
 */
export interface Agent {
  /** Agent type identifier (e.g., 'claude-code', 'opencode') */
  type: string;
  /** Agent version (e.g., 'latest', 'v1.2.3') */
  version: string;
  /** Agent-specific settings */
  settings?: Record<string, unknown>;
}

/**
 * Delivery configuration for task output.
 *
 * Specifies how the agent's work should be delivered.
 */
export interface Delivery {
  /** How to deliver the results */
  mode: 'pr' | 'branch' | 'patch';
  /** Target branch for PR or branch delivery */
  targetBranch?: string;
}

/**
 * Output configuration for API responses.
 *
 * Controls the format and style of API responses.
 */
export interface OutputConfig {
  /** Output format */
  format: 'text' | 'basic-text' | 'json' | 'stream-json';
  /** Output flavor (native agent output vs. Agent Harbor format) */
  flavor: 'native' | 'ah';
  /** Whether to disable interactive features */
  nonInteractive?: boolean;
}

// =============================================================================
// Task Types
// =============================================================================

/**
 * Request body for creating a new task.
 *
 * A task represents a unit of work to be performed by an AI agent.
 */
export interface CreateTaskRequest {
  /** Tenant identifier for multi-tenant deployments */
  tenantId?: string;
  /** Project identifier for organizing tasks */
  projectId?: string;
  /** The prompt describing what the agent should do */
  prompt: string;
  /** Repository configuration */
  repo: Repository;
  /** Runtime configuration */
  runtime: Runtime;
  /** Agent configuration */
  agent: Agent;
  /** Local filesystem path for in-place task execution */
  workspace_path?: string;
  /** Working copy mode: 'in_place', 'git_worktree', 'overlay', 'snapshot' */
  working_copy_mode?: string;
  /** Delivery configuration */
  delivery?: Delivery;
  /** Output configuration */
  output: OutputConfig;
  /** Custom labels for categorization */
  labels?: Record<string, string>;
  /** Webhook configurations for notifications */
  webhooks?: Array<{
    /** Event type to trigger the webhook */
    event: string;
    /** Webhook URL */
    url: string;
  }>;
}

/**
 * Response from task creation.
 *
 * Contains information about the created session(s).
 */
export interface CreateTaskResponse {
  /** IDs of sessions created for this task */
  session_ids: string[];
  /** Current status of the task */
  status: string;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this task */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
}

// =============================================================================
// Session Types
// =============================================================================

/**
 * All possible session status values.
 *
 * A session progresses through various states during its lifecycle.
 */
export type SessionStatus =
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

/**
 * Version control system configuration for a session.
 *
 * Represents the VCS state that was used when creating the session.
 */
export interface VcsConfig {
  /** Git repository URL */
  repo_url?: string;
  /** Branch name */
  branch?: string;
  /** Specific commit SHA */
  commit?: string;
}

/**
 * Session information from the API.
 *
 * Represents a single agent execution session.
 */
export interface Session {
  /** Unique session identifier */
  id: string;
  /** Tenant identifier */
  tenantId?: string;
  /** Project identifier */
  projectId?: string;
  /** Current session status */
  status: SessionStatus;
  /** ISO 8601 timestamp of session creation */
  createdAt: string;
  /** Original prompt for this session */
  prompt: string;
  /** Version control system configuration */
  vcs: VcsConfig;
  /** Runtime configuration */
  runtime: Runtime;
  /** Agent configuration */
  agent: Agent;
  /** Delivery configuration */
  delivery?: Delivery;
  /** Custom labels */
  labels?: Record<string, string>;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this session */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
  /** Last 3 events for SSR pre-population (active sessions only) */
  recent_events?: (SessionEvent | Record<string, unknown>)[];
}

/**
 * Paginated list of sessions.
 */
export interface SessionsListResponse {
  /** Array of sessions */
  items: Session[];
  /** Pagination metadata */
  pagination: {
    /** Current page number (1-indexed) */
    page: number;
    /** Number of items per page */
    perPage: number;
    /** Total number of items */
    total: number;
    /** Total number of pages */
    totalPages: number;
  };
}

// =============================================================================
// Session Event Types
// =============================================================================

/**
 * Discriminated union for all session event types.
 *
 * Events are emitted via SSE as the session progresses.
 */
export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent;

/**
 * Event indicating a session status change.
 */
export interface StatusEvent {
  type: 'status';
  /** Session ID this event belongs to */
  sessionId: string;
  /** New status value */
  status: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Log message event from the session.
 */
export interface LogEvent {
  type: 'log';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Log level (info, warn, error, debug) */
  level: string;
  /** Log message content */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Progress update event.
 */
export interface ProgressEvent {
  type: 'progress';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Progress percentage (0-100) */
  progress: number;
  /** Current stage description */
  stage: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Agent thinking/reasoning event.
 */
export interface ThinkingEvent {
  type: 'thinking';
  /** Session ID this event belongs to */
  sessionId: string;
  /** The agent's thought or reasoning */
  thought: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Tool execution event.
 *
 * Emitted when the agent executes a tool (file read, bash command, etc.).
 */
export interface ToolExecutionEvent {
  type: 'tool_execution';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Name of the tool being executed */
  tool_name: string;
  /** Arguments passed to the tool */
  tool_args: Record<string, unknown>;
  /** Output from the tool (if completed) */
  tool_output?: string;
  /** Status of tool execution */
  tool_status?: string;
  /** Last line of output (for streaming) */
  last_line?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * File edit event.
 *
 * Emitted when the agent modifies a file.
 */
export interface FileEditEvent {
  type: 'file_edit';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Path to the edited file */
  file_path: string;
  /** Number of lines added */
  lines_added?: number;
  /** Number of lines removed */
  lines_removed?: number;
  /** Preview of the diff */
  diff_preview?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Handler function for session events.
 */
export type SessionEventHandler = (event: SessionEvent) => void;

// =============================================================================
// Log Types
// =============================================================================

/**
 * A single log entry.
 */
export interface LogEntry {
  /** Log level */
  level: string;
  /** Log message */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Response from session logs endpoint.
 */
export interface LogsResponse {
  /** Array of log entries */
  logs: LogEntry[];
}

// =============================================================================
// Metadata Types
// =============================================================================

/**
 * Agent type metadata.
 *
 * Describes an available agent type and its versions.
 */
export interface AgentType {
  /** Agent type identifier */
  type: string;
  /** Available versions */
  versions: string[];
  /** JSON Schema reference for agent settings */
  settingsSchemaRef?: string;
}

/**
 * Runtime type metadata.
 *
 * Describes an available runtime environment.
 */
export interface RuntimeType {
  /** Runtime type identifier */
  type: string;
  /** Available container images */
  images?: string[];
  /** Supported paths */
  paths?: string[];
  /** Available sandbox profiles */
  sandboxProfiles?: string[];
}

/**
 * Repository metadata.
 */
export interface RepositoryItem {
  /** Repository identifier */
  id: string;
  /** Repository name */
  name: string;
  /** Default branch */
  branch: string;
  /** Latest commit SHA */
  lastCommit: string;
  /** Repository URL */
  url?: string;
}

/**
 * Paginated list of repositories.
 */
export interface RepositoriesListResponse {
  /** Array of repositories */
  items: RepositoryItem[];
  /** Pagination metadata */
  pagination: {
    page: number;
    perPage: number;
    total: number;
    totalPages: number;
  };
}

// =============================================================================
// Draft Types
// =============================================================================

/**
 * Request body for creating a draft task.
 *
 * Drafts allow users to save task configurations before execution.
 */
export interface DraftCreate {
  /** The prompt describing what the agent should do */
  prompt: string;
  /** Repository configuration */
  repo: {
    mode: 'git' | 'upload' | 'none';
    url?: string;
    branch?: string;
  };
  /** Agent configurations (supports multiple agents) */
  agents: Array<{
    type: string;
    version: string;
    instances: number;
  }>;
  /** Runtime configuration */
  runtime: {
    type: 'devcontainer' | 'local' | 'disabled';
  };
  /** Delivery configuration */
  delivery: {
    mode: 'pr' | 'branch' | 'patch';
  };
}

/**
 * Full draft task returned by server.
 *
 * Includes server-managed fields like ID and timestamps.
 */
export interface DraftTask extends DraftCreate {
  /** Unique draft identifier */
  id: string;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 last update timestamp */
  updatedAt: string;
}

/**
 * Updates to draft tasks.
 *
 * Excludes server-managed fields that cannot be updated.
 */
export type DraftUpdate = Partial<Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'>>;

// =============================================================================
// Feedback Types (Human-in-the-Loop)
// =============================================================================

/**
 * Priority levels for feedback requests.
 */
export type FeedbackPriority = 'low' | 'normal' | 'high' | 'critical';

/**
 * Types of feedback that can be requested.
 */
export type FeedbackType = 'question' | 'options' | 'confirmation' | 'information';

/**
 * Option for multiple-choice feedback.
 */
export interface FeedbackOption {
  /** Unique option identifier */
  id: string;
  /** Display label */
  label: string;
  /** Optional description */
  description?: string;
}

/**
 * Request for human feedback.
 */
export interface FeedbackRequest {
  /** Unique request identifier */
  id: string;
  /** Type of feedback requested */
  type: FeedbackType;
  /** The question or information to present */
  question: string;
  /** Additional context */
  context?: string;
  /** Request priority */
  priority: FeedbackPriority;
  /** Available options (for 'options' type) */
  options?: FeedbackOption[];
  /** Timeout in milliseconds */
  timeoutMs?: number;
  /** ISO 8601 creation timestamp */
  createdAt: string;
}

/**
 * Response to a feedback request.
 */
export interface FeedbackResponse {
  /** ID of the request being responded to */
  requestId: string;
  /** The response value */
  value: string;
  /** Additional notes or explanation */
  notes?: string;
  /** ISO 8601 response timestamp */
  respondedAt: string;
}
