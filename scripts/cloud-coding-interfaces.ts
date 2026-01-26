/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Shared abstractions for cloud coding agent system
 *
 * This file defines the core interfaces and types used across all cloud coding agents.
 * These agents run asynchronously in cloud infrastructure and create pull requests.
 */

// =============================================================================
// Core Data Structures
// =============================================================================

/**
 * Task submission options
 * Configuration for submitting a new coding task to the cloud
 */
export interface TaskSubmitOptions {
  /** Repository identifier (e.g., "zah/dotfiles-vim", "torvalds/linux") */
  repo: string;

  /** Task prompt/description (what the agent should do) */
  prompt: string;

  /** Optional branch name (if not auto-generated) */
  branch?: string;

  /** Number of parallel attempts (for services that support it) */
  parallel?: number;
}

/**
 * Task status enumeration
 * Represents the current state of a cloud coding task
 */
export enum TaskStatus {
  /** Task is queued, waiting to start */
  QUEUED = 'queued',

  /** Task is currently running in cloud VM */
  RUNNING = 'running',

  /** Task completed successfully (PR created) */
  COMPLETED = 'completed',

  /** Task failed (error occurred) */
  FAILED = 'failed',

  /** Task was cancelled */
  CANCELLED = 'cancelled',
}

/**
 * Task submission result
 * Information returned after submitting a task
 */
export interface TaskSubmitResult {
  /** Unique session/task ID from the cloud service */
  sessionId: string;

  /** Initial status of the task */
  status: TaskStatus;

  /** Repository being worked on */
  repo: string;

  /** Optional branch name (if created) */
  branch?: string;

  /** Optional message/details */
  message?: string;

  /** Timestamp when task was submitted */
  submittedAt?: string;
}

/**
 * Task status information
 * Current state and progress of a running task
 */
export interface TaskStatusInfo {
  /** Unique session/task ID */
  sessionId: string;

  /** Current status */
  status: TaskStatus;

  /** Repository being worked on */
  repo: string;

  /** Branch name (if available) */
  branch?: string;

  /** Pull request URL (if created) */
  prUrl?: string;

  /** Progress message/description */
  progress?: string;

  /** Optional error message (if failed) */
  error?: string;

  /** Timestamp of last update */
  updatedAt?: string;

  /** Timestamp when task was submitted */
  submittedAt?: string;

  /** Timestamp when task completed (if applicable) */
  completedAt?: string;
}

/**
 * Task list entry
 * Summary information for listing multiple tasks
 */
export interface TaskListEntry {
  /** Unique session/task ID */
  sessionId: string;

  /** Repository being worked on */
  repo: string;

  /** Current status */
  status: TaskStatus;

  /** Optional branch name */
  branch?: string;

  /** Optional PR URL */
  prUrl?: string;

  /** Timestamp when task was submitted */
  submittedAt?: string;
}

/**
 * Task results
 * Information about completed task (changes, PR, etc.)
 */
export interface TaskResults {
  /** Unique session/task ID */
  sessionId: string;

  /** Repository */
  repo: string;

  /** Branch name */
  branch?: string;

  /** Pull request URL */
  prUrl?: string;

  /** Summary of changes made */
  changes?: string;

  /** Commit messages */
  commits?: string[];

  /** Files modified */
  filesModified?: string[];

  /** Test results (if available) */
  testResults?: string;

  /** Timestamp when task completed */
  completedAt?: string;
}

// =============================================================================
// Cloud Coding Agent Interface
// =============================================================================

/**
 * Base interface for cloud coding agents
 * Each cloud coding service (Jules, Cursor Cloud, etc.) implements this interface
 */
export interface ICloudCodingAgent {
  /**
   * Service name (e.g., "Jules", "Cursor Cloud")
   */
  readonly name: string;

  /**
   * Check if the CLI tool is installed
   * @returns true if CLI is available, false otherwise
   */
  isInstalled(): Promise<boolean>;

  /**
   * Check if user is authenticated
   * @returns true if authenticated, false otherwise
   */
  isAuthenticated(): Promise<boolean>;

  /**
   * Submit a new task to the cloud
   *
   * @param options - Task submission options
   * @returns Task submission result with session ID
   * @throws Error if submission fails or CLI not installed
   */
  submitTask(options: TaskSubmitOptions): Promise<TaskSubmitResult>;

  /**
   * Get status of a running/completed task
   *
   * @param sessionId - Unique task/session ID
   * @returns Current task status and progress
   * @throws Error if session not found or query fails
   */
  getTaskStatus(sessionId: string): Promise<TaskStatusInfo>;

  /**
   * List all active and recent tasks
   *
   * @returns Array of task list entries
   * @throws Error if listing fails
   */
  listTasks(): Promise<TaskListEntry[]>;

  /**
   * Pull results from a completed task
   *
   * @param sessionId - Unique task/session ID
   * @returns Task results including PR URL and changes
   * @throws Error if session not found or pull fails
   */
  pullResults(sessionId: string): Promise<TaskResults>;

  /**
   * Optional: Cancel a running task
   *
   * @param sessionId - Unique task/session ID
   * @returns true if cancelled successfully
   * @throws Error if cancellation fails
   */
  cancelTask?(sessionId: string): Promise<boolean>;
}

// =============================================================================
// CLI Execution Types
// =============================================================================

/**
 * CLI command execution result
 */
export interface CliResult {
  /** Exit code (0 for success) */
  exitCode: number;

  /** Standard output */
  stdout: string;

  /** Standard error */
  stderr: string;

  /** Whether command succeeded */
  success: boolean;
}

/**
 * CLI execution options
 */
export interface CliOptions {
  /** Command to execute */
  command: string;

  /** Arguments array */
  args: string[];

  /** Optional timeout in milliseconds */
  timeout?: number;

  /** Optional working directory */
  cwd?: string;

  /** Optional environment variables */
  env?: Record<string, string>;
}

// =============================================================================
// Configuration
// =============================================================================

/**
 * Service configuration
 */
export interface ServiceConfig {
  /** CLI command name (e.g., "jules", "cursor") */
  cliCommand: string;

  /** Default timeout for CLI operations (ms) */
  defaultTimeout?: number;

  /** Default repository (if not specified in task) */
  defaultRepo?: string;

  /** Enable performance monitoring (default: true) */
  enablePerformanceMonitoring?: boolean;

  /** Enable retry logic with exponential backoff (default: true) */
  enableRetry?: boolean;

  /** Maximum retry attempts for transient failures (default: 3) */
  maxRetryAttempts?: number;

  /** Enable resource limit enforcement (default: true) */
  enableResourceLimits?: boolean;

  /** Maximum concurrent sessions (default: 5) */
  maxConcurrentSessions?: number;
}

// =============================================================================
// Error Types
// =============================================================================

/**
 * Cloud coding agent error
 */
export class CloudCodingAgentError extends Error {
  constructor(
    message: string,
    public readonly code: string,
    public readonly details?: any,
  ) {
    super(message);
    this.name = 'CloudCodingAgentError';
  }
}

/**
 * Error codes for cloud coding operations
 */
export enum ErrorCode {
  /** CLI tool not installed */
  CLI_NOT_INSTALLED = 'CLI_NOT_INSTALLED',

  /** User not authenticated */
  NOT_AUTHENTICATED = 'NOT_AUTHENTICATED',

  /** Network error */
  NETWORK_ERROR = 'NETWORK_ERROR',

  /** Invalid session ID */
  INVALID_SESSION = 'INVALID_SESSION',

  /** Task submission failed */
  SUBMIT_FAILED = 'SUBMIT_FAILED',

  /** Task status query failed */
  STATUS_FAILED = 'STATUS_FAILED',

  /** Task listing failed */
  LIST_FAILED = 'LIST_FAILED',

  /** Results pull failed */
  PULL_FAILED = 'PULL_FAILED',

  /** Parsing error */
  PARSE_ERROR = 'PARSE_ERROR',

  /** Unknown error */
  UNKNOWN = 'UNKNOWN',
}

// =============================================================================
// Utility Types
// =============================================================================

/**
 * Result type for operations that can fail
 */
export type Result<T, E = Error> = { success: true; value: T } | { success: false; error: E };
