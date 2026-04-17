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
// Task Executor Types
// =============================================================================
// These types support the --task-executor integration for selecting between
// native (direct agent execution) and agent-harbor (orchestrated) execution.
// See: specs/Public/Task-Executor-Integration.status.org M1

/**
 * Task executor engine selection.
 *
 * Controls how agent tasks are executed:
 * - `native`: Direct agent execution (default for REST API clients)
 * - `agent-harbor`: Orchestrated execution via Start-Up Agent and loop driver (default for GUI)
 */
export type TaskExecutorEngine = 'native' | 'agent-harbor';

/**
 * Node.js interpreter selection.
 *
 * When using the `agent-harbor` task executor, a Node.js runtime is required
 * to execute the TypeScript loop driver.
 *
 * - `auto`: Automatically detect the best available interpreter (Electron > node)
 * - `electron`: Use the Electron binary bundled with the GUI application
 * - Custom path: Use a specific Node.js executable at the given path (any other string value)
 */
export type NodejsInterpreter = 'auto' | 'electron' | string;

/**
 * Task executor configuration for API requests.
 *
 * Combines the executor engine selection with Node.js interpreter settings.
 * The `nodejsInterpreter` setting is only relevant when `engine` is set to
 * `agent-harbor`.
 *
 * Default Values:
 * - For REST API requests: `engine` defaults to `native`
 * - For GUI requests: `engine` defaults to `agent-harbor`
 *
 * @example
 * ```typescript
 * // Native execution (direct agent)
 * const native: TaskExecutorRequest = { engine: 'native' };
 *
 * // Agent Harbor orchestrated execution with Electron
 * const guiDefault: TaskExecutorRequest = {
 *   engine: 'agent-harbor',
 *   nodejsInterpreter: 'electron'
 * };
 *
 * // Agent Harbor with custom Node.js path
 * const customNode: TaskExecutorRequest = {
 *   engine: 'agent-harbor',
 *   nodejsInterpreter: '/usr/local/bin/node'
 * };
 * ```
 */
export interface TaskExecutorRequest {
  /** The execution engine: "native" or "agent-harbor" */
  engine?: TaskExecutorEngine;
  /** Node.js interpreter for agent-harbor executor: "auto", "electron", or a path */
  nodejsInterpreter?: NodejsInterpreter;
}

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
  /** Optional explicit ACP stdio launch command. When set, the server uses
   * this exact command instead of auto-discovering ACP agents. */
  acpStdioLaunchCommand?: {
    binary: string;
    args: string[];
  };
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
  /** Agent configuration(s) for task execution */
  agents: Agent[];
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
  /**
   * LLM provider configuration (API URL, key, style).
   *
   * When specified, spawned agents will use this provider instead of defaults.
   * Used to route agents through the LLM API Proxy in E2E tests.
   */
  llmProvider?: {
    apiStyle: 'openai' | 'anthropic';
    baseUrl: string;
    apiKey: string;
    model?: string | undefined;
  };
  /**
   * Task executor configuration for selecting execution mode.
   *
   * Controls whether the task is executed directly (native) or via the
   * Agent Harbor long-horizon loop driver (agent-harbor).
   *
   * Defaults to `native` for REST API clients.
   */
  taskExecutor?: TaskExecutorRequest;
  /**
   * Starting point mode or ID for workspace provisioning.
   *
   * When set, the task will be launched from a specific starting point
   * instead of the default repository branch. Accepted values:
   * - `"clean"` : use a clean-build starting point
   * - `"dirty"` : use a dirty capture of the current working copy
   * - Any other string is treated as a specific starting point ID
   *
   * Omit this field to let the system choose automatically.
   */
  fromSnapshot?: string;
  /**
   * Client-selected context files (spec documents) to include in the
   * manager agent's prompt context. When provided, the server merges
   * these with its own semantic search results, giving client selections
   * priority (score 1.0).
   *
   * Each entry is a workspace-relative file path (e.g., "specs/Public/Auth.md").
   */
  contextFiles?: string[];
  /**
   * Parent session ID for event fan-out. Child session events are
   * automatically wrapped in SubAgent events and broadcast to the parent.
   */
  parentSessionId?: string;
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

/**
 * Request body for creating a new session.
 *
 * A session represents a single agent execution instance. Sessions can be
 * standalone or belong to a task (for long-horizon workflows).
 */
export interface CreateSessionRequest {
  /**
   * Optional task ID that this session belongs to.
   * If not provided, creates a standalone session.
   */
  taskId?: string;
  /** The prompt/instruction for this session */
  prompt: string;
  /**
   * Role of this session in the loop (implementation, coordinator, reviewer, supervisor).
   * Only meaningful when taskId is provided.
   */
  role?: string;
  /**
   * Path to the workspace directory for this session.
   * Inherits from task if not specified and taskId is provided.
   */
  workspacePath?: string;
  /** Agent configuration for this session */
  agent?: Agent;
  /** Output configuration for the session execution */
  output?: OutputConfig;
  /**
   * Task executor configuration for selecting execution mode.
   *
   * Controls whether the session is executed directly (native) or via the
   * Agent Harbor long-horizon loop driver (agent-harbor).
   *
   * Defaults to `native` for REST API clients.
   */
  taskExecutor?: TaskExecutorRequest;
  /** Labels for session categorization and filtering */
  labels?: Record<string, string>;
}

/**
 * Response from session creation.
 *
 * Contains information about the created session.
 */
export interface CreateSessionResponse {
  /** Unique session identifier */
  sessionId: string;
  /** Current session status */
  status: SessionStatus;
  /** HATEOAS links for related resources */
  links: {
    /** Link to this session */
    self: string;
    /** Link to event stream */
    events: string;
    /** Link to logs */
    logs: string;
  };
}

// =============================================================================
// Session Event Types
// =============================================================================

/**
 * Agent error event.
 *
 * Emitted when the agent encounters an error during execution.
 * Matches Rust `SessionErrorEvent` (type tag: `"error"`).
 */
export interface SessionErrorEvent {
  type: 'error';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Error message */
  message: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/** Sub-agent event wrapping a regular SessionEvent with sub-agent identity */
export interface SubAgentEvent {
  type: 'sub_agent';
  subAgentId: string;
  parentSessionId: string;
  /** The inner event from the sub-agent, same type as any SessionEvent */
  innerEvent: SessionEvent;
  timestamp: number;
}

/** Delegation lifecycle event */
export interface DelegationEvent {
  type: 'delegation';
  kind: 'started' | 'step' | 'completed';
  description?: string;
  activeSubAgents: number;
  totalSubAgents: number;
  payload?: Record<string, unknown>;
  timestamp: number;
}

/**
 * Manager orchestration event.
 * Each `kind` maps to a specific REST API action the manager harness took.
 */
export interface OrchestrationEvent {
  type: 'orchestration';
  kind:
    | 'task_created'
    | 'session_created'
    | 'prompt_sent'
    | 'session_cancelled'
    | 'snapshot_created'
    | 'branch_created'
    | 'milestone_updated'
    | 'review_requested'
    | 'memory_updated'
    | 'specs_searched';
  targetSessionId?: string;
  description?: string;
  payload?: Record<string, unknown>;
  timestamp: number;
}

/**
 * Discriminated union for all session event types.
 *
 * Events are emitted via SSE as the session progresses.
 * The `type` field is the discriminator, matching the Rust `SessionEvent` enum
 * which uses `#[serde(tag = "type", rename_all = "snake_case")]`.
 */
export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent
  | SessionFileReadEvent
  | SessionUserInputEvent
  | SessionPlanEvent
  | SessionTurnCompleteEvent
  | SessionDiffEvent
  | SessionErrorEvent
  | SubAgentEvent
  | DelegationEvent
  | OrchestrationEvent;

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
  /** Exit code (for shell commands, typically 0-255) */
  exit_code?: number;
  /** Output metrics (bytes, lines, tokens, stderr_bytes) */
  output_metrics?: OutputMetrics;
  /** Pipeline stages for shell command pipelines */
  pipeline_stages?: PipelineStage[];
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
 * File read event.
 *
 * Emitted when the agent reads a file.
 */
export interface SessionFileReadEvent {
  type: 'file_read';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Path to the file being read */
  file_path: string;
  /** Starting line number (1-indexed, optional) */
  start_line?: number;
  /** Ending line number (1-indexed, optional) */
  end_line?: number;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * User input event.
 *
 * Emitted when a user provides input during a session ("YOU WROTE" / "YOU SAID" cards).
 */
export interface SessionUserInputEvent {
  type: 'user_input';
  /** Session ID this event belongs to */
  sessionId: string;
  /** User input content */
  content: string;
  /** Input type: 'text' or 'audio' */
  input_type: 'text' | 'audio';
  /** User identifier (for collaborative sessions) */
  user_id?: string;
  /** User display name (for collaborative sessions) */
  user_name?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Priority level for plan entries.
 */
export type PlanPriority = 'high' | 'medium' | 'low';

/**
 * Status for plan entries.
 */
export type PlanStatus = 'pending' | 'in_progress' | 'completed';

/**
 * A single entry in an agent plan.
 */
export interface SessionPlanEntry {
  /** Entry content/description */
  content: string;
  /** Priority: 'high', 'medium', 'low' */
  priority: PlanPriority;
  /** Status: 'pending', 'in_progress', 'completed' */
  status: PlanStatus;
}

/**
 * Agent plan update event.
 *
 * Emitted when the agent creates or updates a plan.
 */
export interface SessionPlanEvent {
  type: 'plan';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Plan entries */
  entries: SessionPlanEntry[];
  /** Whether this is an update to an existing plan (vs initial plan) */
  is_update: boolean;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * LLM turn completion event.
 *
 * Emitted when the LLM finishes responding to a prompt. Carries the stop reason
 * and token usage metrics from the LLM API response.
 */
export interface SessionTurnCompleteEvent {
  type: 'turn_complete';
  /** Session ID this event belongs to */
  sessionId: string;
  /**
   * Why the LLM stopped generating.
   * Common values: 'end_turn', 'tool_use', 'max_tokens', 'stop_sequence'
   */
  stop_reason: string;
  /** Input tokens consumed for this turn (from LLM API response) */
  input_tokens: number;
  /** Output tokens generated for this turn (from LLM API response) */
  output_tokens: number;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Diff event emitted after automatic snapshotting.
 *
 * Contains the old and new text of a file that was modified.
 * Large diffs may be truncated with head/tail fragments.
 */
export interface SessionDiffEvent {
  type: 'diff';
  /** Session ID this event belongs to */
  sessionId: string;
  /** Absolute or workspace-relative path to the file */
  path: string;
  /** Optional tool execution identifier associated with the diff */
  tool_execution_id?: string;
  /** Full previous text when payload is small enough */
  old_text?: string;
  /** Full new text when payload is small enough */
  new_text?: string;
  /** Leading context when diff is truncated */
  old_text_head?: string;
  /** Trailing context when diff is truncated */
  old_text_tail?: string;
  /** Leading context for new text when truncated */
  new_text_head?: string;
  /** Trailing context for new text when truncated */
  new_text_tail?: string;
  /** Whether the diff payload was truncated */
  truncated?: boolean;
  /** URL where the complete diff can be fetched */
  full_diff_url?: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Output metrics for tool results.
 *
 * Contains metrics about the output produced by a tool execution.
 */
export interface OutputMetrics {
  /** Output size in bytes */
  bytes: number;
  /** Number of lines in output */
  lines: number;
  /** Token count (for LLM context tracking, 0 if not tracked) */
  tokens: number;
  /** Stderr bytes (subset of total bytes, 0 if not tracked) */
  stderr_bytes: number;
}

/**
 * Pipeline stage information for shell command pipelines.
 *
 * Each stage represents a command in a piped shell command (e.g., grep | awk | sort).
 */
export interface PipelineStage {
  /** Command name (e.g., 'grep', 'awk', 'sort') */
  command: string;
  /** Exit code for this stage (null if skipped) */
  exit_code: number | null;
  /** Output bytes from this stage */
  output_bytes: number;
  /** Whether this stage was skipped (previous stage failed) */
  skipped: boolean;
}

/**
 * Handler function for session events.
 */
export type SessionEventHandler = (event: SessionEvent) => void;

// =============================================================================
// Session Event Type Guards
// =============================================================================

/**
 * Type guard for StatusEvent.
 */
export const isStatusEvent = (e: SessionEvent): e is StatusEvent => e.type === 'status';

/**
 * Type guard for LogEvent.
 */
export const isLogEvent = (e: SessionEvent): e is LogEvent => e.type === 'log';

/**
 * Type guard for ProgressEvent.
 */
export const isProgressEvent = (e: SessionEvent): e is ProgressEvent => e.type === 'progress';

/**
 * Type guard for ThinkingEvent.
 */
export const isThinkingEvent = (e: SessionEvent): e is ThinkingEvent => e.type === 'thinking';

/**
 * Type guard for ToolExecutionEvent.
 */
export const isToolExecutionEvent = (e: SessionEvent): e is ToolExecutionEvent =>
  e.type === 'tool_execution';

/**
 * Type guard for FileEditEvent.
 */
export const isFileEditEvent = (e: SessionEvent): e is FileEditEvent => e.type === 'file_edit';

/**
 * Type guard for SessionFileReadEvent.
 */
export const isFileReadEvent = (e: SessionEvent): e is SessionFileReadEvent =>
  e.type === 'file_read';

/**
 * Type guard for SessionUserInputEvent.
 */
export const isUserInputEvent = (e: SessionEvent): e is SessionUserInputEvent =>
  e.type === 'user_input';

/**
 * Type guard for SessionPlanEvent.
 */
export const isPlanEvent = (e: SessionEvent): e is SessionPlanEvent => e.type === 'plan';

/**
 * Type guard for SessionTurnCompleteEvent.
 */
export const isTurnCompleteEvent = (e: SessionEvent): e is SessionTurnCompleteEvent =>
  e.type === 'turn_complete';

/**
 * Type guard for SessionDiffEvent.
 */
export const isDiffEvent = (e: SessionEvent): e is SessionDiffEvent => e.type === 'diff';

/**
 * Type guard for SessionErrorEvent.
 */
export const isErrorEvent = (e: SessionEvent): e is SessionErrorEvent => e.type === 'error';

/**
 * Type guard for SubAgentEvent.
 */
export const isSubAgentEvent = (e: SessionEvent): e is SubAgentEvent => e.type === 'sub_agent';

/**
 * Type guard for DelegationEvent.
 */
export const isDelegationEvent = (e: SessionEvent): e is DelegationEvent => e.type === 'delegation';

/**
 * Type guard for OrchestrationEvent.
 */
export const isOrchestrationEvent = (e: SessionEvent): e is OrchestrationEvent =>
  e.type === 'orchestration';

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

// =============================================================================
// Executor Summary Types (M12)
// =============================================================================

/**
 * Per-OS executor count for the summary badge.
 */
export interface OsExecutorCount {
  /** Total executors registered for this OS */
  total: number;
  /** Executors currently available for this OS */
  available: number;
}

/**
 * Compact executor summary for dashboard badge display.
 *
 * Returned by `GET /api/v1/executors/summary`.
 */
export interface ExecutorSummaryResponse {
  /** Total number of registered executors */
  total: number;
  /** Number of executors currently available for task assignment */
  available: number;
  /** Per-OS breakdown of executor counts (keys: "linux", "macos", "windows") */
  byOs: Record<string, OsExecutorCount>;
}

// =============================================================================
// Fleet Availability Types (M12.3)
// =============================================================================

/**
 * Availability information for a single operating system.
 */
export interface OsAvailability {
  /** Operating system identifier (e.g., "linux", "macos", "windows") */
  os: string;
  /** Total number of registered hosts for this OS */
  total: number;
  /** Number of hosts currently available for assignment */
  available: number;
  /** List of available host names for this OS */
  hosts?: string[];
}

/**
 * Query parameters for filtering fleet availability.
 */
export interface FleetAvailabilityQuery {
  /** Filter by operating system (linux, macos, windows) */
  os?: string;
  /** Filter by host status (available, unavailable) */
  status?: string;
  /** Filter by host tag (for future use) */
  tag?: string;
}

/**
 * Response from the fleet availability endpoint.
 *
 * Returned by `GET /api/v1/executors/fleet-availability`.
 */
export interface FleetAvailabilityResponse {
  /** Total number of registered hosts across all OSes */
  totalHosts: number;
  /** Total number of hosts currently available for assignment */
  availableHosts: number;
  /** Per-OS availability breakdown */
  byOs: OsAvailability[];
}

// =============================================================================
// Milestone Progress Types (M13)
// =============================================================================

/**
 * Counts of done vs total deliverables.
 */
export interface DeliverableCounts {
  /** Number of completed deliverables */
  done: number;
  /** Total number of deliverables */
  total: number;
}

/**
 * Counts of verification test results.
 */
export interface VerificationCounts {
  /** Tests with status: passing */
  passing: number;
  /** Tests with status: failing */
  failing: number;
  /** Tests with status: pending */
  pending: number;
}

/**
 * Progress for a single milestone.
 */
export interface MilestoneDetail {
  /** Milestone identifier (e.g., "M0", "M1") */
  id: string;
  /** Milestone title */
  title: string;
  /** Milestone status (e.g., "completed", "planned", "in_progress") */
  status: string;
  /** Deliverable checkbox counts */
  deliverables: DeliverableCounts;
  /** Verification test result counts */
  verifications: VerificationCounts;
}

/**
 * Aggregated summary for a milestone file's progress.
 */
export interface MilestoneSummary {
  /** Total number of milestones in the file */
  totalMilestones: number;
  /** Number of milestones with status: completed */
  completedMilestones: number;
  /** Overall progress percentage (0-100) */
  progressPercent: number;
  /** Title of the current milestone (if any) */
  currentMilestoneTitle?: string;
}

/**
 * Parsed progress from a single `.milestones.org` file.
 */
export interface MilestoneFileProgress {
  /** Relative path of the file within the workspace */
  path: string;
  /** Document title */
  title: string;
  /** Current milestone ID */
  currentMilestone?: string;
  /** Document status */
  status: string;
  /** Last updated date */
  lastUpdated?: string;
  /** Individual milestone entries */
  milestones: MilestoneDetail[];
  /** Aggregated summary */
  summary: MilestoneSummary;
}

/**
 * Summary of a pending feedback request (for the "Feedback Required" badge).
 */
export interface PendingFeedbackItem {
  /** Feedback request ID */
  feedbackId: string;
  /** Type of feedback */
  feedbackType: string;
  /** The question or prompt */
  question: string;
  /** When the feedback was requested (ISO 8601) */
  createdAt: string;
  /** Feedback status */
  status: string;
}

/**
 * Response for `GET /api/v1/tasks/{id}/milestones`.
 */
export interface MilestoneProgressResponse {
  /** The task ID this progress belongs to */
  taskId: string;
  /** Progress parsed from each `.milestones.org` file */
  files: MilestoneFileProgress[];
  /** Pending feedback requests for this task */
  pendingFeedback: PendingFeedbackItem[];
}

// =============================================================================
// Feedback List/Respond Types (REST API)
// =============================================================================

/**
 * Status of a feedback request in its lifecycle.
 */
export type FeedbackStatus = 'pending' | 'answered' | 'expired' | 'withdrawn';

/**
 * Links for feedback request resources.
 */
export interface FeedbackLinks {
  /** Link to this feedback request resource */
  self: string;
  /** Link to respond to this feedback request */
  respond: string;
  /** Link to HTML content (if content_dir is set) */
  content?: string;
}

/**
 * Feedback request details as returned by the REST API list/get endpoints.
 *
 * This is distinct from the existing `FeedbackRequest` type which represents
 * the in-session feedback request structure.
 */
export interface FeedbackResponseItem {
  /** Unique identifier */
  id: string;
  /** Task ID that owns this feedback request */
  taskId: string;
  /** Session ID that created this request */
  sessionId?: string;
  /** Type of feedback being requested */
  type: FeedbackType;
  /** The question or message */
  question: string;
  /** Options for multiple choice */
  options?: FeedbackOption[];
  /** Path to content directory */
  contentDir?: string;
  /** Current status */
  status: FeedbackStatus;
  /** User's response (if answered) */
  response?: unknown;
  /** ISO 8601 creation timestamp */
  createdAt: string;
  /** ISO 8601 last update timestamp */
  updatedAt: string;
  /** Optional expiration timestamp */
  expiresAt?: string;
  /** Links to related resources */
  links: FeedbackLinks;
}

/**
 * Response from listing feedback requests for a task.
 *
 * Returned by `GET /api/v1/tasks/{id}/feedback`.
 */
export interface FeedbackListResponse {
  /** Task ID that owns these feedback requests */
  taskId: string;
  /** List of feedback requests */
  items: FeedbackResponseItem[];
  /** Total number of feedback requests for this task */
  total: number;
}

/**
 * Request body for submitting a response to a feedback request.
 */
export interface RespondToFeedbackRequest {
  /** The user's response value */
  response: unknown;
}

/**
 * Response from submitting a feedback response.
 *
 * Returned by `POST /api/v1/tasks/{id}/feedback/{fid}/respond`.
 */
export interface RespondToFeedbackResponse {
  /** Feedback request ID */
  id: string;
  /** Task ID */
  taskId: string;
  /** New status (should be "answered") */
  status: FeedbackStatus;
  /** Human-readable message */
  message?: string;
}

// =============================================================================
// Semantic Search Types
// =============================================================================

/**
 * Status of a workspace's semantic index.
 *
 * Returned by `GET /api/v1/semantic-search/status`.
 */
export interface SemanticSearchStatusResponse {
  /** Whether the semantic index exists */
  exists: boolean;
  /** Number of indexed documents (if index exists) */
  documentCount?: number;
  /** Path to the database file */
  dbPath: string;
}

/**
 * Request body for semantic search.
 */
export interface SemanticSearchRequest {
  /** Path to the workspace directory */
  workspacePath: string;
  /** Search query string */
  query: string;
  /** Optional document type filters */
  docTypes?: string[];
  /** Maximum number of results */
  limit?: number;
}

/**
 * Metadata about an indexed document.
 */
export interface DocumentMeta {
  /** Unique identifier (typically the relative file path) */
  id: string;
  /** Path to the source file */
  sourcePath: string;
  /** Document type */
  docType: string;
  /** Human-readable title */
  title: string;
  /** ISO 8601 timestamp of last modification */
  lastModified: string;
  /** Optional tags */
  tags: string[];
}

/**
 * How a search result was matched.
 */
export type MatchType = 'keyword' | 'semantic' | 'hybrid';

/**
 * A search result with relevance scoring.
 */
export interface RankedResult {
  /** The matched document's metadata */
  document: DocumentMeta;
  /** Fused relevance score (0.0-1.0) */
  score: number;
  /** Best-matching text excerpt */
  snippet: string;
  /** How this result was matched */
  matchType: MatchType;
}

/**
 * Response from semantic search.
 *
 * Returned by `POST /api/v1/semantic-search`.
 */
export interface SemanticSearchResponse {
  /** Ranked search results */
  results: RankedResult[];
  /** The query that was searched */
  query: string;
  /** Total number of indexed documents */
  documentCount: number;
}

// =============================================================================
// Task Diff Types
// =============================================================================

/**
 * Response for `GET /api/v1/tasks/{id}/diff`.
 *
 * Returns the accumulated git diff for a task's workspace.
 */
export interface TaskDiffResponse {
  /** The task ID */
  taskId: string;
  /** Absolute path to the workspace directory */
  workspacePath: string;
  /** Full unified diff */
  diff: string;
  /** Short stat summary */
  stat: string;
  /** Number of files changed */
  filesChanged: number;
  /** Total lines added */
  linesAdded: number;
  /** Total lines removed */
  linesRemoved: number;
  /** List of untracked files */
  untrackedFiles: string[];
}
