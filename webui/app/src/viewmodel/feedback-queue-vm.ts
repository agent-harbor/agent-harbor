/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-12: Feedback Queue ViewModel
 *
 * Manages list of pending feedback requests across tasks. The feedback queue
 * provides a centralized view of all pending feedback requests, allowing users
 * to quickly see and respond to agent-initiated questions from any task.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. External services (API fetching, timers)
 * are expected to be driven externally with results passed back into the ViewModel.
 *
 * **Key Behaviors** (from spec Section 3.4.4):
 * - Shows all pending feedback requests across tasks
 * - Badge shows total count (totalCount property)
 * - Sorted by expiry (urgent first, items without expiry at end)
 * - Clicking item opens FeedbackPanelVM (via onOpenRequest callback)
 * - Updates time remaining periodically (via updateTimeRemaining method)
 *
 * **Feedback Queue Layout** (from spec):
 * ```
 * +----------------------------------------------------------------------+
 * | Pending Feedback (3)                                                  |
 * +----------------------------------------------------------------------+
 * | 1. Authentication method choice              [Expires: 23h] [Open ->] |
 * | 2. Database schema approval                  [Expires: 47h] [Open ->] |
 * | 3. UI layout preference                      [Expires: 71h] [Open ->] |
 * +----------------------------------------------------------------------+
 * ```
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const queue = new FeedbackQueueVM({
 *   onOpenRequest: (item) => openFeedbackPanel(item),
 *   onToggle: (expanded) => saveExpandedState(expanded),
 * });
 *
 * // Add requests from API
 * queue.addRequest({
 *   id: 'fb-123',
 *   taskId: 'task-1',
 *   taskName: 'Implement authentication',
 *   question: 'Which authentication method should we use?',
 *   type: 'options',
 *   expiresAt: new Date(Date.now() + 24 * 60 * 60 * 1000),
 * });
 *
 * // Update time remaining periodically
 * setInterval(() => queue.updateTimeRemaining(), 1000);
 *
 * // User opens a request
 * queue.openRequest('fb-123');
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Feedback request type determining the UI and response format.
 *
 * Semantic enum - View layer maps to appropriate icons/colors:
 * - question: Free-form text question
 * - options: Multiple choice selection
 * - confirmation: Yes/No decision
 * - information: Informational message requiring acknowledgment
 */
export type FeedbackType = 'question' | 'options' | 'confirmation' | 'information';

/**
 * Urgency level for a feedback request based on time remaining.
 *
 * Semantic enum - View layer maps to colors/styles:
 * - expired: Request has expired (timeRemaining === 0)
 * - critical: Less than 1 hour remaining
 * - urgent: Less than 24 hours remaining
 * - normal: More than 24 hours remaining
 * - none: No expiry (timeRemaining < 0)
 */
export type FeedbackUrgency = 'expired' | 'critical' | 'urgent' | 'normal' | 'none';

/**
 * A single item in the feedback queue.
 */
export interface FeedbackQueueItem {
  /** Unique identifier for this feedback request */
  id: string;
  /** Task ID this feedback belongs to */
  taskId: string;
  /** Task name for display (may be truncated) */
  taskName: string;
  /** The question text (may be truncated for display) */
  question: string;
  /** Type of feedback request */
  type: FeedbackType;
  /** When the feedback request expires (null = no expiry) */
  expiresAt: Date | null;
  /** Time remaining until expiry in milliseconds (-1 = no expiry, 0 = expired) */
  timeRemaining: number;
}

/**
 * Data for adding a new feedback request to the queue.
 */
export interface FeedbackQueueAddData {
  /** Unique identifier for this feedback request */
  id: string;
  /** Task ID this feedback belongs to */
  taskId: string;
  /** Task name for display */
  taskName: string;
  /** The question text */
  question: string;
  /** Type of feedback request */
  type: FeedbackType;
  /** When the feedback request expires (optional) */
  expiresAt?: Date | null;
}

/**
 * Configuration for the FeedbackQueueVM.
 */
export interface FeedbackQueueConfig {
  /** Initial list of feedback requests */
  requests?: FeedbackQueueAddData[];
  /** Initial expanded state (default: false) */
  expanded?: boolean;
  /** Callback when a request is opened */
  onOpenRequest?: (item: FeedbackQueueItem) => void;
  /** Callback when the queue is toggled open/closed */
  onToggle?: (expanded: boolean) => void;
  /** Callback when a request is added */
  onRequestAdded?: (item: FeedbackQueueItem) => void;
  /** Callback when a request is removed */
  onRequestRemoved?: (id: string) => void;
  /** Callback when time remaining changes */
  onTimeRemainingUpdate?: () => void;
  /** Maximum length for truncated question display (default: 50) */
  maxQuestionLength?: number;
  /** Maximum length for truncated task name display (default: 30) */
  maxTaskNameLength?: number;
}

// =============================================================================
// Constants
// =============================================================================

/** Default maximum length for truncated questions */
const DEFAULT_MAX_QUESTION_LENGTH = 50;

/** Default maximum length for truncated task names */
const DEFAULT_MAX_TASK_NAME_LENGTH = 30;

/** Time threshold for critical urgency (1 hour in ms) */
const CRITICAL_THRESHOLD_MS = 60 * 60 * 1000;

/** Time threshold for urgent urgency (24 hours in ms) */
const URGENT_THRESHOLD_MS = 24 * 60 * 60 * 1000;

/** All valid feedback types */
export const ALL_FEEDBACK_TYPES: readonly FeedbackType[] = [
  'question',
  'options',
  'confirmation',
  'information',
] as const;

/** All urgency levels in order from most to least urgent */
export const ALL_URGENCY_LEVELS: readonly FeedbackUrgency[] = [
  'expired',
  'critical',
  'urgent',
  'normal',
  'none',
] as const;

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Validates that a feedback type is valid.
 *
 * @param type - Feedback type to validate
 * @returns True if valid
 */
export function isValidFeedbackType(type: string): type is FeedbackType {
  return ALL_FEEDBACK_TYPES.includes(type as FeedbackType);
}

/**
 * Calculates time remaining until expiry in milliseconds.
 *
 * @param expiresAt - Expiry date (null = no expiry)
 * @param now - Current time (defaults to Date.now())
 * @returns Time remaining in ms, or -1 if no expiry, or 0 if expired
 */
export function calculateTimeRemaining(expiresAt: Date | null, now: number = Date.now()): number {
  if (expiresAt === null) {
    return -1; // No expiry
  }

  const remaining = expiresAt.getTime() - now;
  return Math.max(0, remaining);
}

/**
 * Formats time remaining for display.
 *
 * Format rules:
 * - No expiry: returns empty string
 * - Expired: "Expired"
 * - Less than 1 minute: "Xs"
 * - Less than 1 hour: "Xm"
 * - Less than 1 day: "Xh"
 * - 1 day or more: "Xd"
 *
 * @param timeRemainingMs - Time remaining in milliseconds (-1 for no expiry)
 * @returns Formatted time remaining string
 */
export function formatTimeRemaining(timeRemainingMs: number): string {
  if (timeRemainingMs < 0) {
    return ''; // No expiry
  }

  if (timeRemainingMs === 0) {
    return 'Expired';
  }

  const totalSeconds = Math.floor(timeRemainingMs / 1000);
  const totalMinutes = Math.floor(totalSeconds / 60);
  const totalHours = Math.floor(totalMinutes / 60);
  const totalDays = Math.floor(totalHours / 24);

  // Less than 1 minute: show seconds
  if (totalMinutes === 0) {
    return `${totalSeconds}s`;
  }

  // Less than 1 hour: show minutes only
  if (totalHours === 0) {
    return `${totalMinutes}m`;
  }

  // Less than 1 day: show hours
  if (totalDays === 0) {
    return `${totalHours}h`;
  }

  // 1 day or more: show days
  return `${totalDays}d`;
}

/**
 * Determines the urgency level based on time remaining.
 *
 * @param timeRemainingMs - Time remaining in milliseconds (-1 for no expiry)
 * @returns Urgency level
 */
export function getUrgencyLevel(timeRemainingMs: number): FeedbackUrgency {
  if (timeRemainingMs < 0) {
    return 'none'; // No expiry
  }

  if (timeRemainingMs === 0) {
    return 'expired';
  }

  if (timeRemainingMs < CRITICAL_THRESHOLD_MS) {
    return 'critical';
  }

  if (timeRemainingMs < URGENT_THRESHOLD_MS) {
    return 'urgent';
  }

  return 'normal';
}

/**
 * Checks if a feedback request has expired.
 *
 * @param expiresAt - Expiry date (null = no expiry)
 * @param now - Current time (defaults to Date.now())
 * @returns True if expired
 */
export function isFeedbackExpired(expiresAt: Date | null, now: number = Date.now()): boolean {
  if (expiresAt === null) {
    return false;
  }
  return now >= expiresAt.getTime();
}

/**
 * Truncates text to a maximum length, adding ellipsis if needed.
 *
 * @param text - Text to truncate
 * @param maxLength - Maximum length
 * @returns Truncated text
 */
export function truncateText(text: string, maxLength: number): string {
  if (text.length <= maxLength) {
    return text;
  }
  return text.substring(0, maxLength - 3) + '...';
}

/**
 * Creates a deep copy of a FeedbackQueueItem.
 *
 * @param item - Item to copy
 * @returns A new FeedbackQueueItem with the same values
 */
export function cloneFeedbackQueueItem(item: FeedbackQueueItem): FeedbackQueueItem {
  return {
    id: item.id,
    taskId: item.taskId,
    taskName: item.taskName,
    question: item.question,
    type: item.type,
    expiresAt: item.expiresAt ? new Date(item.expiresAt.getTime()) : null,
    timeRemaining: item.timeRemaining,
  };
}

/**
 * Compares two feedback queue items for sorting by expiry.
 *
 * Sort order:
 * 1. Expired items first (oldest expiry first)
 * 2. Items with expiry, sorted by time remaining (urgent first)
 * 3. Items without expiry last
 *
 * @param a - First item
 * @param b - Second item
 * @returns Comparison result for sort
 */
export function compareByExpiry(a: FeedbackQueueItem, b: FeedbackQueueItem): number {
  // Both have no expiry - maintain original order (stable sort)
  if (a.timeRemaining < 0 && b.timeRemaining < 0) {
    return 0;
  }

  // Item without expiry goes last
  if (a.timeRemaining < 0) {
    return 1;
  }
  if (b.timeRemaining < 0) {
    return -1;
  }

  // Both have expiry - sort by time remaining (less time = first)
  return a.timeRemaining - b.timeRemaining;
}

/**
 * Validates a feedback queue add data object.
 *
 * @param data - Data to validate
 * @returns Array of error messages (empty if valid)
 */
export function validateFeedbackQueueAddData(data: FeedbackQueueAddData): string[] {
  const errors: string[] = [];

  if (!data.id || data.id.trim() === '') {
    errors.push('Feedback ID is required');
  }

  if (!data.taskId || data.taskId.trim() === '') {
    errors.push('Task ID is required');
  }

  if (!data.taskName || data.taskName.trim() === '') {
    errors.push('Task name is required');
  }

  if (!data.question || data.question.trim() === '') {
    errors.push('Question is required');
  }

  if (!isValidFeedbackType(data.type)) {
    errors.push(`Invalid feedback type: ${data.type}`);
  }

  return errors;
}

/**
 * Counts items by feedback type.
 *
 * @param items - Items to count
 * @returns Map of type to count
 */
export function countByType(items: FeedbackQueueItem[]): Map<FeedbackType, number> {
  const counts = new Map<FeedbackType, number>();
  for (const type of ALL_FEEDBACK_TYPES) {
    counts.set(type, 0);
  }
  for (const item of items) {
    const count = counts.get(item.type) ?? 0;
    counts.set(item.type, count + 1);
  }
  return counts;
}

/**
 * Counts items by urgency level.
 *
 * @param items - Items to count
 * @returns Map of urgency to count
 */
export function countByUrgency(items: FeedbackQueueItem[]): Map<FeedbackUrgency, number> {
  const counts = new Map<FeedbackUrgency, number>();
  for (const urgency of ALL_URGENCY_LEVELS) {
    counts.set(urgency, 0);
  }
  for (const item of items) {
    const urgency = getUrgencyLevel(item.timeRemaining);
    const count = counts.get(urgency) ?? 0;
    counts.set(urgency, count + 1);
  }
  return counts;
}

/**
 * Counts items by task ID.
 *
 * @param items - Items to count
 * @returns Map of task ID to count
 */
export function countByTask(items: FeedbackQueueItem[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const item of items) {
    const count = counts.get(item.taskId) ?? 0;
    counts.set(item.taskId, count + 1);
  }
  return counts;
}

/**
 * Filters items by task ID.
 *
 * @param items - Items to filter
 * @param taskId - Task ID to filter by
 * @returns Filtered items
 */
export function filterByTask(items: FeedbackQueueItem[], taskId: string): FeedbackQueueItem[] {
  return items.filter((item) => item.taskId === taskId);
}

/**
 * Filters items by feedback type.
 *
 * @param items - Items to filter
 * @param type - Feedback type to filter by
 * @returns Filtered items
 */
export function filterByType(items: FeedbackQueueItem[], type: FeedbackType): FeedbackQueueItem[] {
  return items.filter((item) => item.type === type);
}

/**
 * Filters items by urgency level.
 *
 * @param items - Items to filter
 * @param urgency - Urgency level to filter by
 * @returns Filtered items
 */
export function filterByUrgency(
  items: FeedbackQueueItem[],
  urgency: FeedbackUrgency,
): FeedbackQueueItem[] {
  return items.filter((item) => getUrgencyLevel(item.timeRemaining) === urgency);
}

/**
 * Finds an item by ID.
 *
 * @param items - Items to search
 * @param id - ID to find
 * @returns Found item or undefined
 */
export function findItemById(
  items: FeedbackQueueItem[],
  id: string,
): FeedbackQueueItem | undefined {
  return items.find((item) => item.id === id);
}

/**
 * Checks if an item with the given ID exists.
 *
 * @param items - Items to search
 * @param id - ID to check
 * @returns True if exists
 */
export function itemExists(items: FeedbackQueueItem[], id: string): boolean {
  return items.some((item) => item.id === id);
}

/**
 * Gets the most urgent item from a list.
 *
 * @param items - Items to search
 * @returns Most urgent item or undefined
 */
export function getMostUrgent(items: FeedbackQueueItem[]): FeedbackQueueItem | undefined {
  if (items.length === 0) {
    return undefined;
  }

  // Create a sorted copy and return the first
  const sorted = [...items].sort(compareByExpiry);
  return sorted[0];
}

/**
 * Gets the first expired item from a list.
 *
 * @param items - Items to search
 * @returns First expired item or undefined
 */
export function getFirstExpired(items: FeedbackQueueItem[]): FeedbackQueueItem | undefined {
  return items.find((item) => item.timeRemaining === 0);
}

/**
 * Gets all expired items from a list.
 *
 * @param items - Items to search
 * @returns Expired items
 */
export function getExpiredItems(items: FeedbackQueueItem[]): FeedbackQueueItem[] {
  return items.filter((item) => item.timeRemaining === 0);
}

/**
 * Gets unique task IDs from a list of items.
 *
 * @param items - Items to extract task IDs from
 * @returns Set of unique task IDs
 */
export function getUniqueTaskIds(items: FeedbackQueueItem[]): Set<string> {
  return new Set(items.map((item) => item.taskId));
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Feedback Queue.
 *
 * Manages state for the feedback queue:
 * - List of pending feedback requests
 * - Expand/collapse state
 * - Sorting by expiry
 * - Time remaining updates
 * - Opening specific requests
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (colors, styling, icons).
 */
export class FeedbackQueueVM {
  private _requests: FeedbackQueueItem[] = [];
  private _isExpanded: boolean = false;
  private _lastTimeUpdate: number = 0;

  // Configuration
  private _maxQuestionLength: number;
  private _maxTaskNameLength: number;

  // Callbacks
  private _onOpenRequest: ((item: FeedbackQueueItem) => void) | undefined;
  private _onToggle: ((expanded: boolean) => void) | undefined;
  private _onRequestAdded: ((item: FeedbackQueueItem) => void) | undefined;
  private _onRequestRemoved: ((id: string) => void) | undefined;
  private _onTimeRemainingUpdate: (() => void) | undefined;

  /**
   * Creates a new FeedbackQueueVM instance.
   *
   * @param config - Configuration with callbacks and settings
   */
  constructor(config: FeedbackQueueConfig = {}) {
    this._maxQuestionLength = config.maxQuestionLength ?? DEFAULT_MAX_QUESTION_LENGTH;
    this._maxTaskNameLength = config.maxTaskNameLength ?? DEFAULT_MAX_TASK_NAME_LENGTH;
    this._isExpanded = config.expanded ?? false;

    this._onOpenRequest = config.onOpenRequest;
    this._onToggle = config.onToggle;
    this._onRequestAdded = config.onRequestAdded;
    this._onRequestRemoved = config.onRequestRemoved;
    this._onTimeRemainingUpdate = config.onTimeRemainingUpdate;

    // Initialize with provided requests
    if (config.requests) {
      for (const request of config.requests) {
        this.addRequest(request);
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Request List Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets a copy of all requests, sorted by expiry (urgent first).
   */
  get requests(): FeedbackQueueItem[] {
    return this._requests.map(cloneFeedbackQueueItem);
  }

  /**
   * Gets the total count of pending requests.
   */
  get totalCount(): number {
    return this._requests.length;
  }

  /**
   * Gets whether there are any pending requests.
   */
  get hasRequests(): boolean {
    return this._requests.length > 0;
  }

  /**
   * Gets whether there are multiple requests.
   */
  get hasMultipleRequests(): boolean {
    return this._requests.length > 1;
  }

  /**
   * Gets whether the queue is empty.
   */
  get isEmpty(): boolean {
    return this._requests.length === 0;
  }

  // ---------------------------------------------------------------------------
  // Expand/Collapse State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the queue dropdown is expanded.
   */
  get isExpanded(): boolean {
    return this._isExpanded;
  }

  /**
   * Gets whether the queue dropdown is collapsed.
   */
  get isCollapsed(): boolean {
    return !this._isExpanded;
  }

  /**
   * Expands the queue dropdown.
   */
  expand(): void {
    if (this._isExpanded) {
      return;
    }
    this._isExpanded = true;
    if (this._onToggle) {
      this._onToggle(true);
    }
  }

  /**
   * Collapses the queue dropdown.
   */
  collapse(): void {
    if (!this._isExpanded) {
      return;
    }
    this._isExpanded = false;
    if (this._onToggle) {
      this._onToggle(false);
    }
  }

  /**
   * Toggles the queue dropdown open/closed state.
   */
  toggle(): void {
    if (this._isExpanded) {
      this.collapse();
    } else {
      this.expand();
    }
  }

  /**
   * Sets the expanded state directly.
   *
   * @param expanded - New expanded state
   */
  setExpanded(expanded: boolean): void {
    if (expanded) {
      this.expand();
    } else {
      this.collapse();
    }
  }

  // ---------------------------------------------------------------------------
  // Request Management
  // ---------------------------------------------------------------------------

  /**
   * Adds a new request to the queue.
   *
   * @param data - Request data
   * @returns The added item, or null if validation fails or ID already exists
   */
  addRequest(data: FeedbackQueueAddData): FeedbackQueueItem | null {
    // Validate input
    const errors = validateFeedbackQueueAddData(data);
    if (errors.length > 0) {
      return null;
    }

    // Check for duplicate ID
    if (itemExists(this._requests, data.id)) {
      return null;
    }

    // Calculate time remaining
    const expiresAt = data.expiresAt ?? null;
    const timeRemaining = calculateTimeRemaining(expiresAt);

    // Create item
    const item: FeedbackQueueItem = {
      id: data.id,
      taskId: data.taskId,
      taskName: data.taskName,
      question: data.question,
      type: data.type,
      expiresAt,
      timeRemaining,
    };

    // Add to list
    this._requests.push(item);

    // Sort by expiry
    this.sortByExpiry();

    // Trigger callback
    if (this._onRequestAdded) {
      this._onRequestAdded(cloneFeedbackQueueItem(item));
    }

    return cloneFeedbackQueueItem(item);
  }

  /**
   * Removes a request from the queue.
   *
   * @param id - Request ID to remove
   * @returns True if removed, false if not found
   */
  removeRequest(id: string): boolean {
    const index = this._requests.findIndex((item) => item.id === id);
    if (index === -1) {
      return false;
    }

    this._requests.splice(index, 1);

    // Trigger callback
    if (this._onRequestRemoved) {
      this._onRequestRemoved(id);
    }

    return true;
  }

  /**
   * Opens a request by ID.
   *
   * @param id - Request ID to open
   * @returns True if found and opened, false if not found
   */
  openRequest(id: string): boolean {
    const item = findItemById(this._requests, id);
    if (!item) {
      return false;
    }

    // Trigger callback
    if (this._onOpenRequest) {
      this._onOpenRequest(cloneFeedbackQueueItem(item));
    }

    return true;
  }

  /**
   * Clears all requests from the queue.
   */
  clearAll(): void {
    const ids = this._requests.map((item) => item.id);
    this._requests = [];

    // Trigger callbacks for each removed item
    if (this._onRequestRemoved) {
      for (const id of ids) {
        this._onRequestRemoved(id);
      }
    }
  }

  /**
   * Sets the requests list, replacing any existing requests.
   *
   * @param requests - New requests list
   */
  setRequests(requests: FeedbackQueueAddData[]): void {
    this._requests = [];
    for (const request of requests) {
      this.addRequest(request);
    }
  }

  // ---------------------------------------------------------------------------
  // Sorting
  // ---------------------------------------------------------------------------

  /**
   * Sorts requests by expiry (urgent first).
   *
   * This is called automatically when adding requests, but can be
   * called manually after updating time remaining.
   */
  sortByExpiry(): void {
    this._requests.sort(compareByExpiry);
  }

  // ---------------------------------------------------------------------------
  // Time Remaining Updates
  // ---------------------------------------------------------------------------

  /**
   * Updates time remaining for all requests based on current time.
   *
   * Should be called periodically (e.g., every second) to update countdown.
   *
   * @param now - Current time (defaults to Date.now())
   */
  updateTimeRemaining(now: number = Date.now()): void {
    let changed = false;

    for (const item of this._requests) {
      if (item.expiresAt === null) {
        continue;
      }

      const previous = item.timeRemaining;
      item.timeRemaining = calculateTimeRemaining(item.expiresAt, now);

      if (previous !== item.timeRemaining) {
        changed = true;
      }
    }

    this._lastTimeUpdate = now;

    // Re-sort if times changed
    if (changed) {
      this.sortByExpiry();

      if (this._onTimeRemainingUpdate) {
        this._onTimeRemainingUpdate();
      }
    }
  }

  /**
   * Gets the last time the time remaining was updated.
   */
  get lastTimeUpdate(): number {
    return this._lastTimeUpdate;
  }

  // ---------------------------------------------------------------------------
  // Lookup Methods
  // ---------------------------------------------------------------------------

  /**
   * Gets a request by ID.
   *
   * @param id - Request ID
   * @returns The request, or undefined if not found
   */
  getRequest(id: string): FeedbackQueueItem | undefined {
    const item = findItemById(this._requests, id);
    return item ? cloneFeedbackQueueItem(item) : undefined;
  }

  /**
   * Checks if a request exists.
   *
   * @param id - Request ID to check
   * @returns True if exists
   */
  hasRequest(id: string): boolean {
    return itemExists(this._requests, id);
  }

  /**
   * Gets the first (most urgent) request.
   */
  get firstRequest(): FeedbackQueueItem | undefined {
    const first = this._requests[0];
    if (!first) {
      return undefined;
    }
    return cloneFeedbackQueueItem(first);
  }

  /**
   * Gets the last (least urgent) request.
   */
  get lastRequest(): FeedbackQueueItem | undefined {
    const last = this._requests[this._requests.length - 1];
    if (!last) {
      return undefined;
    }
    return cloneFeedbackQueueItem(last);
  }

  /**
   * Gets the most urgent request.
   */
  get mostUrgent(): FeedbackQueueItem | undefined {
    const item = getMostUrgent(this._requests);
    return item ? cloneFeedbackQueueItem(item) : undefined;
  }

  // ---------------------------------------------------------------------------
  // Filtering by Task
  // ---------------------------------------------------------------------------

  /**
   * Gets requests for a specific task.
   *
   * @param taskId - Task ID to filter by
   * @returns Requests for the task
   */
  getRequestsForTask(taskId: string): FeedbackQueueItem[] {
    return filterByTask(this._requests, taskId).map(cloneFeedbackQueueItem);
  }

  /**
   * Gets the count of requests for a specific task.
   *
   * @param taskId - Task ID to count
   * @returns Count of requests
   */
  getCountForTask(taskId: string): number {
    return filterByTask(this._requests, taskId).length;
  }

  /**
   * Checks if there are requests for a specific task.
   *
   * @param taskId - Task ID to check
   * @returns True if there are requests
   */
  hasRequestsForTask(taskId: string): boolean {
    return this.getCountForTask(taskId) > 0;
  }

  /**
   * Gets unique task IDs that have pending requests.
   */
  get taskIds(): string[] {
    return Array.from(getUniqueTaskIds(this._requests));
  }

  /**
   * Gets the number of unique tasks with pending requests.
   */
  get taskCount(): number {
    return getUniqueTaskIds(this._requests).size;
  }

  // ---------------------------------------------------------------------------
  // Filtering by Type
  // ---------------------------------------------------------------------------

  /**
   * Gets requests of a specific type.
   *
   * @param type - Feedback type to filter by
   * @returns Requests of the type
   */
  getRequestsByType(type: FeedbackType): FeedbackQueueItem[] {
    return filterByType(this._requests, type).map(cloneFeedbackQueueItem);
  }

  /**
   * Gets the count of requests of a specific type.
   *
   * @param type - Feedback type to count
   * @returns Count of requests
   */
  getCountByType(type: FeedbackType): number {
    return filterByType(this._requests, type).length;
  }

  /**
   * Gets counts for all feedback types.
   */
  get typeCounts(): Map<FeedbackType, number> {
    return countByType(this._requests);
  }

  // ---------------------------------------------------------------------------
  // Filtering by Urgency
  // ---------------------------------------------------------------------------

  /**
   * Gets requests of a specific urgency level.
   *
   * @param urgency - Urgency level to filter by
   * @returns Requests of the urgency level
   */
  getRequestsByUrgency(urgency: FeedbackUrgency): FeedbackQueueItem[] {
    return filterByUrgency(this._requests, urgency).map(cloneFeedbackQueueItem);
  }

  /**
   * Gets the count of requests of a specific urgency level.
   *
   * @param urgency - Urgency level to count
   * @returns Count of requests
   */
  getCountByUrgency(urgency: FeedbackUrgency): number {
    return filterByUrgency(this._requests, urgency).length;
  }

  /**
   * Gets counts for all urgency levels.
   */
  get urgencyCounts(): Map<FeedbackUrgency, number> {
    return countByUrgency(this._requests);
  }

  /**
   * Gets the urgency level of a specific request.
   *
   * @param id - Request ID
   * @returns Urgency level, or undefined if not found
   */
  getUrgency(id: string): FeedbackUrgency | undefined {
    const item = findItemById(this._requests, id);
    if (!item) {
      return undefined;
    }
    return getUrgencyLevel(item.timeRemaining);
  }

  // ---------------------------------------------------------------------------
  // Expired Items
  // ---------------------------------------------------------------------------

  /**
   * Gets whether there are any expired requests.
   */
  get hasExpired(): boolean {
    return this._requests.some((item) => item.timeRemaining === 0);
  }

  /**
   * Gets the count of expired requests.
   */
  get expiredCount(): number {
    return this._requests.filter((item) => item.timeRemaining === 0).length;
  }

  /**
   * Gets all expired requests.
   */
  get expiredRequests(): FeedbackQueueItem[] {
    return getExpiredItems(this._requests).map(cloneFeedbackQueueItem);
  }

  /**
   * Removes all expired requests from the queue.
   *
   * @returns Number of removed requests
   */
  removeExpired(): number {
    const expiredIds = this._requests.filter((item) => item.timeRemaining === 0).map((item) => item.id);

    for (const id of expiredIds) {
      this.removeRequest(id);
    }

    return expiredIds.length;
  }

  // ---------------------------------------------------------------------------
  // Truncated Display Values
  // ---------------------------------------------------------------------------

  /**
   * Gets a truncated question for display.
   *
   * @param id - Request ID
   * @returns Truncated question, or undefined if not found
   */
  getTruncatedQuestion(id: string): string | undefined {
    const item = findItemById(this._requests, id);
    if (!item) {
      return undefined;
    }
    return truncateText(item.question, this._maxQuestionLength);
  }

  /**
   * Gets a truncated task name for display.
   *
   * @param id - Request ID
   * @returns Truncated task name, or undefined if not found
   */
  getTruncatedTaskName(id: string): string | undefined {
    const item = findItemById(this._requests, id);
    if (!item) {
      return undefined;
    }
    return truncateText(item.taskName, this._maxTaskNameLength);
  }

  /**
   * Gets the formatted time remaining for a request.
   *
   * @param id - Request ID
   * @returns Formatted time remaining, or undefined if not found
   */
  getFormattedTimeRemaining(id: string): string | undefined {
    const item = findItemById(this._requests, id);
    if (!item) {
      return undefined;
    }
    return formatTimeRemaining(item.timeRemaining);
  }

  /**
   * Gets the maximum question length for truncation.
   */
  get maxQuestionLength(): number {
    return this._maxQuestionLength;
  }

  /**
   * Gets the maximum task name length for truncation.
   */
  get maxTaskNameLength(): number {
    return this._maxTaskNameLength;
  }

  // ---------------------------------------------------------------------------
  // Callback Management
  // ---------------------------------------------------------------------------

  /**
   * Sets the onOpenRequest callback.
   *
   * @param callback - New callback
   */
  setOnOpenRequest(callback: ((item: FeedbackQueueItem) => void) | undefined): void {
    this._onOpenRequest = callback;
  }

  /**
   * Sets the onToggle callback.
   *
   * @param callback - New callback
   */
  setOnToggle(callback: ((expanded: boolean) => void) | undefined): void {
    this._onToggle = callback;
  }

  /**
   * Sets the onRequestAdded callback.
   *
   * @param callback - New callback
   */
  setOnRequestAdded(callback: ((item: FeedbackQueueItem) => void) | undefined): void {
    this._onRequestAdded = callback;
  }

  /**
   * Sets the onRequestRemoved callback.
   *
   * @param callback - New callback
   */
  setOnRequestRemoved(callback: ((id: string) => void) | undefined): void {
    this._onRequestRemoved = callback;
  }

  /**
   * Sets the onTimeRemainingUpdate callback.
   *
   * @param callback - New callback
   */
  setOnTimeRemainingUpdate(callback: (() => void) | undefined): void {
    this._onTimeRemainingUpdate = callback;
  }

  // ---------------------------------------------------------------------------
  // Reset
  // ---------------------------------------------------------------------------

  /**
   * Resets the ViewModel to initial state.
   */
  reset(): void {
    this._requests = [];
    this._isExpanded = false;
    this._lastTimeUpdate = 0;
  }

  // ---------------------------------------------------------------------------
  // Summary
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];

    parts.push(`${this._requests.length} request(s)`);
    parts.push(this._isExpanded ? 'expanded' : 'collapsed');

    if (this.hasExpired) {
      parts.push(`${this.expiredCount} expired`);
    }

    const urgentCount = this.getCountByUrgency('urgent') + this.getCountByUrgency('critical');
    if (urgentCount > 0) {
      parts.push(`${urgentCount} urgent`);
    }

    parts.push(`${this.taskCount} task(s)`);

    return parts.join(' | ');
  }
}
