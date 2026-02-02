/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-9: Task Header ViewModel
 *
 * Task-level status display with session summary, elapsed time tracking,
 * feedback indicator, and action button state management.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, animations, icons, and visual effects.
 *
 * **Key Behaviors** (from spec Section 3.2):
 * - Enhanced task header showing session information
 * - Status display with icons (View layer maps status -> icon)
 * - Session indicator: "Session X of Y"
 * - Elapsed time display: human-readable format
 * - Feedback badge: Shows count of pending feedback requests
 * - Action buttons: Pause/Resume/Cancel based on task status
 *
 * **Status-Based Button Visibility**:
 * - Pause: visible when status is 'running'
 * - Resume: visible when status is 'paused'
 * - Cancel: visible when status is 'pending', 'running', or 'paused'
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const taskHeader = new TaskHeaderVM({
 *   taskId: 'task-1',
 *   taskName: 'Implement user authentication with JWT',
 *   taskStatus: 'running',
 *   sessionCount: 3,
 *   currentSessionIndex: 2,
 *   elapsedTime: 8100000, // 2h 15m
 *   pendingFeedbackCount: 1,
 *   onPause: () => handlePause(),
 *   onResume: () => handleResume(),
 *   onCancel: () => handleCancel(),
 * });
 *
 * console.log(taskHeader.canPause);        // true (status is 'running')
 * console.log(taskHeader.formatElapsed()); // "2h 15m"
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Task status representing the current state of a task.
 *
 * Semantic enum - View layer maps to icons and styling.
 *
 * - pending: Task is queued but not yet started
 * - running: Task is actively executing
 * - paused: Task execution is paused
 * - completed: Task finished successfully
 * - failed: Task terminated with error
 * - cancelled: Task was cancelled by user
 */
export type TaskStatus = 'pending' | 'running' | 'paused' | 'completed' | 'failed' | 'cancelled';

/**
 * Configuration for the TaskHeaderVM.
 */
export interface TaskHeaderConfig {
  /** Unique task identifier */
  taskId: string;
  /** Task title/prompt (may be full length; VM handles truncation) */
  taskName: string;
  /** Current task status */
  taskStatus: TaskStatus;
  /** Total number of sessions */
  sessionCount: number;
  /** Current active session (1-based index) */
  currentSessionIndex: number;
  /** Total task duration in milliseconds */
  elapsedTime: number;
  /** Number of pending feedback requests */
  pendingFeedbackCount: number;
  /** Callback when pause is requested */
  onPause?: () => void;
  /** Callback when resume is requested */
  onResume?: () => void;
  /** Callback when cancel is requested */
  onCancel?: () => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/** Maximum number of characters shown in the task name before truncation. */
const TASK_NAME_TRUNCATION_LENGTH = 50;

/**
 * Truncates a task name to a maximum length, appending ellipsis if needed.
 *
 * @param name - The full task name/prompt
 * @param maxLength - Maximum character length before truncation (default: 50)
 * @returns The possibly-truncated task name
 */
export function truncateTaskName(name: string, maxLength = TASK_NAME_TRUNCATION_LENGTH): string {
  if (name.length <= maxLength) {
    return name;
  }
  return `${name.slice(0, maxLength)}...`;
}

/**
 * Determines if the pause button should be visible based on task status.
 *
 * Pause is only available when the task is running.
 *
 * @param status - Current task status
 * @returns True if pause button should be visible
 */
export function canPauseForStatus(status: TaskStatus): boolean {
  return status === 'running';
}

/**
 * Determines if the resume button should be visible based on task status.
 *
 * Resume is only available when the task is paused.
 *
 * @param status - Current task status
 * @returns True if resume button should be visible
 */
export function canResumeForStatus(status: TaskStatus): boolean {
  return status === 'paused';
}

/**
 * Determines if the cancel button should be visible based on task status.
 *
 * Cancel is available when the task is pending, running, or paused.
 *
 * @param status - Current task status
 * @returns True if cancel button should be visible
 */
export function canCancelForStatus(status: TaskStatus): boolean {
  return status === 'pending' || status === 'running' || status === 'paused';
}

/**
 * Checks if the task status indicates the task is in a terminal state.
 *
 * Terminal states: completed, failed, cancelled
 *
 * @param status - Current task status
 * @returns True if the task is in a terminal state
 */
export function isTerminalStatus(status: TaskStatus): boolean {
  return status === 'completed' || status === 'failed' || status === 'cancelled';
}

/**
 * Checks if the task status indicates the task is active (can be worked on).
 *
 * Active states: pending, running, paused
 *
 * @param status - Current task status
 * @returns True if the task is in an active state
 */
export function isActiveStatus(status: TaskStatus): boolean {
  return status === 'pending' || status === 'running' || status === 'paused';
}

/**
 * Formats elapsed time in milliseconds to a human-readable string.
 *
 * Format rules:
 * - Less than 1 minute: "Xs" (e.g., "45s")
 * - Less than 1 hour: "Xm Ys" (e.g., "5m 30s")
 * - Less than 1 day: "Xh Ym" (e.g., "2h 15m")
 * - 1 day or more: "Xd Yh" (e.g., "3d 5h")
 *
 * @param elapsedMs - Elapsed time in milliseconds
 * @returns Human-readable elapsed time string
 */
export function formatElapsedTime(elapsedMs: number): string {
  // Handle negative values - treat as 0
  if (elapsedMs < 0) {
    elapsedMs = 0;
  }

  const totalSeconds = Math.floor(elapsedMs / 1000);
  const totalMinutes = Math.floor(totalSeconds / 60);
  const totalHours = Math.floor(totalMinutes / 60);
  const totalDays = Math.floor(totalHours / 24);

  const seconds = totalSeconds % 60;
  const minutes = totalMinutes % 60;
  const hours = totalHours % 24;

  // Less than 1 minute: show seconds only
  if (totalMinutes === 0) {
    return `${totalSeconds}s`;
  }

  // Less than 1 hour: show minutes and seconds
  if (totalHours === 0) {
    return `${totalMinutes}m ${seconds}s`;
  }

  // Less than 1 day: show hours and minutes
  if (totalDays === 0) {
    return `${totalHours}h ${minutes}m`;
  }

  // 1 day or more: show days and hours
  return `${totalDays}d ${hours}h`;
}

/**
 * Formats session indicator text.
 *
 * @param currentIndex - Current session (1-based)
 * @param totalCount - Total number of sessions
 * @returns Formatted session text (e.g., "Session 2 of 3")
 */
export function formatSessionIndicator(currentIndex: number, totalCount: number): string {
  if (totalCount === 0) {
    return 'No sessions';
  }
  if (totalCount === 1) {
    return 'Session 1';
  }
  return `Session ${currentIndex} of ${totalCount}`;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Task Header.
 *
 * Manages state for the task header:
 * - Task identity (ID, name)
 * - Task status
 * - Session information (count, current index)
 * - Elapsed time tracking and formatting
 * - Pending feedback count
 * - Action button visibility (pause, resume, cancel)
 * - Action method invocation
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (icons, colors, styling).
 */
export class TaskHeaderVM {
  private _taskId: string;
  private _taskName: string;
  private _taskStatus: TaskStatus;
  private _sessionCount: number;
  private _currentSessionIndex: number;
  private _elapsedTime: number;
  private _pendingFeedbackCount: number;

  private _onPause: (() => void) | undefined;
  private _onResume: (() => void) | undefined;
  private _onCancel: (() => void) | undefined;

  /**
   * Creates a new TaskHeaderVM instance.
   *
   * @param config - Configuration for the task header
   */
  constructor(config: TaskHeaderConfig) {
    this._taskId = config.taskId;
    this._taskName = config.taskName;
    this._taskStatus = config.taskStatus;
    this._sessionCount = config.sessionCount;
    this._currentSessionIndex = config.currentSessionIndex;
    this._elapsedTime = config.elapsedTime;
    this._pendingFeedbackCount = config.pendingFeedbackCount;
    this._onPause = config.onPause;
    this._onResume = config.onResume;
    this._onCancel = config.onCancel;
  }

  // ---------------------------------------------------------------------------
  // Identity Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the unique task identifier.
   */
  get taskId(): string {
    return this._taskId;
  }

  /**
   * Sets the task identifier.
   *
   * @param id - New task ID
   */
  setTaskId(id: string): void {
    this._taskId = id;
  }

  /**
   * Gets the full task name/prompt.
   */
  get taskName(): string {
    return this._taskName;
  }

  /**
   * Gets the truncated task name for display.
   */
  get truncatedTaskName(): string {
    return truncateTaskName(this._taskName);
  }

  /**
   * Sets the task name.
   *
   * @param name - New task name
   */
  setTaskName(name: string): void {
    this._taskName = name;
  }

  // ---------------------------------------------------------------------------
  // Status Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the current task status.
   */
  get taskStatus(): TaskStatus {
    return this._taskStatus;
  }

  /**
   * Sets the task status.
   *
   * @param status - New task status
   */
  setTaskStatus(status: TaskStatus): void {
    this._taskStatus = status;
  }

  /**
   * Gets whether the task is in a terminal state.
   */
  get isTerminal(): boolean {
    return isTerminalStatus(this._taskStatus);
  }

  /**
   * Gets whether the task is in an active state.
   */
  get isActive(): boolean {
    return isActiveStatus(this._taskStatus);
  }

  /**
   * Gets whether the task is currently running.
   */
  get isRunning(): boolean {
    return this._taskStatus === 'running';
  }

  /**
   * Gets whether the task is currently paused.
   */
  get isPaused(): boolean {
    return this._taskStatus === 'paused';
  }

  /**
   * Gets whether the task is pending (not yet started).
   */
  get isPending(): boolean {
    return this._taskStatus === 'pending';
  }

  /**
   * Gets whether the task completed successfully.
   */
  get isCompleted(): boolean {
    return this._taskStatus === 'completed';
  }

  /**
   * Gets whether the task failed.
   */
  get isFailed(): boolean {
    return this._taskStatus === 'failed';
  }

  /**
   * Gets whether the task was cancelled.
   */
  get isCancelled(): boolean {
    return this._taskStatus === 'cancelled';
  }

  // ---------------------------------------------------------------------------
  // Session Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the total number of sessions.
   */
  get sessionCount(): number {
    return this._sessionCount;
  }

  /**
   * Sets the session count.
   *
   * @param count - New session count
   */
  setSessionCount(count: number): void {
    this._sessionCount = Math.max(0, Math.floor(count));
  }

  /**
   * Gets the current session index (1-based).
   */
  get currentSessionIndex(): number {
    return this._currentSessionIndex;
  }

  /**
   * Sets the current session index (1-based).
   *
   * @param index - New session index
   */
  setCurrentSessionIndex(index: number): void {
    this._currentSessionIndex = Math.max(1, Math.floor(index));
  }

  /**
   * Gets the formatted session indicator text.
   *
   * Examples: "No sessions", "Session 1", "Session 2 of 3"
   */
  get sessionIndicator(): string {
    return formatSessionIndicator(this._currentSessionIndex, this._sessionCount);
  }

  /**
   * Gets whether there are multiple sessions.
   */
  get hasMultipleSessions(): boolean {
    return this._sessionCount > 1;
  }

  /**
   * Gets whether there are any sessions.
   */
  get hasSessions(): boolean {
    return this._sessionCount > 0;
  }

  // ---------------------------------------------------------------------------
  // Elapsed Time Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the elapsed time in milliseconds.
   */
  get elapsedTime(): number {
    return this._elapsedTime;
  }

  /**
   * Sets the elapsed time in milliseconds.
   *
   * @param timeMs - New elapsed time
   */
  setElapsedTime(timeMs: number): void {
    this._elapsedTime = Math.max(0, timeMs);
  }

  /**
   * Increments the elapsed time by a given amount.
   *
   * @param deltaMs - Time to add in milliseconds
   */
  incrementElapsedTime(deltaMs: number): void {
    this._elapsedTime = Math.max(0, this._elapsedTime + deltaMs);
  }

  /**
   * Formats the elapsed time for display.
   *
   * @returns Human-readable elapsed time string
   */
  formatElapsed(): string {
    return formatElapsedTime(this._elapsedTime);
  }

  /**
   * Gets the elapsed time in whole seconds.
   */
  get elapsedSeconds(): number {
    return Math.floor(this._elapsedTime / 1000);
  }

  /**
   * Gets the elapsed time in whole minutes.
   */
  get elapsedMinutes(): number {
    return Math.floor(this._elapsedTime / 60000);
  }

  /**
   * Gets the elapsed time in whole hours.
   */
  get elapsedHours(): number {
    return Math.floor(this._elapsedTime / 3600000);
  }

  /**
   * Gets the elapsed time in whole days.
   */
  get elapsedDays(): number {
    return Math.floor(this._elapsedTime / 86400000);
  }

  // ---------------------------------------------------------------------------
  // Feedback Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the number of pending feedback requests.
   */
  get pendingFeedbackCount(): number {
    return this._pendingFeedbackCount;
  }

  /**
   * Sets the pending feedback count.
   *
   * @param count - New pending feedback count
   */
  setPendingFeedbackCount(count: number): void {
    this._pendingFeedbackCount = Math.max(0, Math.floor(count));
  }

  /**
   * Increments the pending feedback count.
   */
  incrementPendingFeedback(): void {
    this._pendingFeedbackCount++;
  }

  /**
   * Decrements the pending feedback count.
   */
  decrementPendingFeedback(): void {
    if (this._pendingFeedbackCount > 0) {
      this._pendingFeedbackCount--;
    }
  }

  /**
   * Gets whether there is any pending feedback.
   */
  get hasPendingFeedback(): boolean {
    return this._pendingFeedbackCount > 0;
  }

  // ---------------------------------------------------------------------------
  // Action Button Visibility
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the pause button should be visible.
   *
   * Pause is only available when the task is running.
   */
  get canPause(): boolean {
    return canPauseForStatus(this._taskStatus);
  }

  /**
   * Gets whether the resume button should be visible.
   *
   * Resume is only available when the task is paused.
   */
  get canResume(): boolean {
    return canResumeForStatus(this._taskStatus);
  }

  /**
   * Gets whether the cancel button should be visible.
   *
   * Cancel is available when the task is pending, running, or paused.
   */
  get canCancel(): boolean {
    return canCancelForStatus(this._taskStatus);
  }

  // ---------------------------------------------------------------------------
  // Action Methods
  // ---------------------------------------------------------------------------

  /**
   * Requests pausing the task.
   *
   * Only has effect if the task can be paused (status is 'running').
   * Triggers the onPause callback if configured.
   */
  pause(): void {
    if (!this.canPause) {
      return;
    }

    if (this._onPause) {
      this._onPause();
    }
  }

  /**
   * Requests resuming the task.
   *
   * Only has effect if the task can be resumed (status is 'paused').
   * Triggers the onResume callback if configured.
   */
  resume(): void {
    if (!this.canResume) {
      return;
    }

    if (this._onResume) {
      this._onResume();
    }
  }

  /**
   * Requests cancelling the task.
   *
   * Only has effect if the task can be cancelled (status is 'pending', 'running', or 'paused').
   * Triggers the onCancel callback if configured.
   */
  cancel(): void {
    if (!this.canCancel) {
      return;
    }

    if (this._onCancel) {
      this._onCancel();
    }
  }

  // ---------------------------------------------------------------------------
  // Callback Management
  // ---------------------------------------------------------------------------

  /**
   * Sets the pause callback.
   *
   * @param callback - New pause callback
   */
  setOnPause(callback: (() => void) | undefined): void {
    this._onPause = callback;
  }

  /**
   * Sets the resume callback.
   *
   * @param callback - New resume callback
   */
  setOnResume(callback: (() => void) | undefined): void {
    this._onResume = callback;
  }

  /**
   * Sets the cancel callback.
   *
   * @param callback - New cancel callback
   */
  setOnCancel(callback: (() => void) | undefined): void {
    this._onCancel = callback;
  }

  // ---------------------------------------------------------------------------
  // Update Method
  // ---------------------------------------------------------------------------

  /**
   * Updates multiple properties at once.
   *
   * @param updates - Partial configuration updates
   */
  update(updates: Partial<Omit<TaskHeaderConfig, 'onPause' | 'onResume' | 'onCancel'>>): void {
    if (updates.taskId !== undefined) {
      this._taskId = updates.taskId;
    }
    if (updates.taskName !== undefined) {
      this._taskName = updates.taskName;
    }
    if (updates.taskStatus !== undefined) {
      this._taskStatus = updates.taskStatus;
    }
    if (updates.sessionCount !== undefined) {
      this._sessionCount = Math.max(0, Math.floor(updates.sessionCount));
    }
    if (updates.currentSessionIndex !== undefined) {
      this._currentSessionIndex = Math.max(1, Math.floor(updates.currentSessionIndex));
    }
    if (updates.elapsedTime !== undefined) {
      this._elapsedTime = Math.max(0, updates.elapsedTime);
    }
    if (updates.pendingFeedbackCount !== undefined) {
      this._pendingFeedbackCount = Math.max(0, Math.floor(updates.pendingFeedbackCount));
    }
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];
    parts.push(`Task ${this._taskId}`);
    parts.push(this._taskStatus);
    parts.push(this.sessionIndicator);
    parts.push(this.formatElapsed());

    if (this._pendingFeedbackCount > 0) {
      parts.push(`${this._pendingFeedbackCount} pending`);
    }

    return parts.join(' | ');
  }
}
