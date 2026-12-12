/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-2: Advanced Options ViewModel
 *
 * Manages the advanced options modal for task launch configuration including
 * execution strategy, review settings, delivery options, and context attachments.
 * This ViewModel provides fine-grained control over how agent tasks are executed.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (strategy selection, validation, attachment management) is synchronous
 * state management. External services (file system operations, API calls) are
 * expected to be driven externally with results passed back into the ViewModel.
 *
 * **Architecture Principle**: ViewModels expose semantic state as enums, not
 * presentation values (colors, CSS classes). Display mapping belongs in the View
 * layer for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const options = new AdvancedOptionsVM({
 *   onOpen: () => trackModalOpen(),
 *   onClose: () => trackModalClose(),
 * });
 *
 * options.open();                              // Show modal
 * options.setStrategy('planning');             // Set execution strategy
 * options.setMaxIterations(5);                 // Configure iterations
 * options.setReviewEnabled(true);              // Enable code review
 * options.setReviewMode('parallel');           // Set review mode
 * options.addAttachment('/path/to/file.ts');   // Add context file
 * options.close();                             // Hide modal
 * ```
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Execution strategy for agent tasks.
 *
 * Semantic enum for execution strategy - View layer maps to visual indicators.
 *
 * - auto: Agent determines optimal approach automatically
 * - one-off: Single execution without iteration
 * - planning: Multi-step planning with iterations
 * - research: Research-focused with deep investigation
 * - custom: User-defined custom strategy with configurable iterations
 */
export type ExecutionStrategy = 'auto' | 'one-off' | 'planning' | 'research' | 'custom';

/**
 * Review mode for code review feature.
 *
 * - sequential: Reviews are performed one at a time
 * - parallel: Reviews can be performed concurrently
 */
export type ReviewMode = 'sequential' | 'parallel';

/**
 * Configuration for the advanced options ViewModel.
 */
export interface AdvancedOptionsConfig {
  /** Callback when modal opens */
  onOpen?: () => void;
  /** Callback when modal closes */
  onClose?: () => void;
  /** Callback when options change */
  onChange?: (options: AdvancedOptionsData) => void;
  /** Default execution strategy (default: 'auto') */
  defaultStrategy?: ExecutionStrategy;
  /** Default max iterations (default: null - auto) */
  defaultMaxIterations?: number | null;
  /** Default review enabled state (default: false) */
  defaultReviewEnabled?: boolean;
  /** Default review mode (default: 'sequential') */
  defaultReviewMode?: ReviewMode;
  /** Default session timeout in minutes (default: null - no timeout) */
  defaultSessionTimeout?: number | null;
  /** Default create PR setting (default: false) */
  defaultCreatePR?: boolean;
  /** Minimum max iterations value (default: 1) */
  minMaxIterations?: number;
  /** Maximum max iterations value (default: 100) */
  maxMaxIterations?: number;
  /** Minimum session timeout in minutes (default: 1) */
  minSessionTimeout?: number;
  /** Maximum session timeout in minutes (default: 480 = 8 hours) */
  maxSessionTimeout?: number;
  /** Maximum number of context attachments (default: 50) */
  maxAttachments?: number;
}

/**
 * Data structure for advanced options state.
 */
export interface AdvancedOptionsData {
  /** Execution strategy */
  executionStrategy: ExecutionStrategy;
  /** Maximum iterations for iterative strategies */
  maxIterations: number | null;
  /** Whether code review is enabled */
  reviewEnabled: boolean;
  /** Review mode when review is enabled */
  reviewMode: ReviewMode;
  /** Session timeout in minutes */
  sessionTimeout: number | null;
  /** Target branch for delivery */
  targetBranch: string | null;
  /** Whether to auto-create PR on completion */
  createPR: boolean;
  /** File paths to include as context */
  contextAttachments: string[];
}

/**
 * Validation error for advanced options fields.
 */
export interface AdvancedOptionsValidation {
  /** Max iterations validation error */
  maxIterationsError: string | null;
  /** Session timeout validation error */
  sessionTimeoutError: string | null;
  /** Target branch validation error */
  targetBranchError: string | null;
  /** Context attachments validation error */
  attachmentsError: string | null;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Strategies that support max iterations configuration.
 *
 * These strategies involve iteration and benefit from a configurable limit.
 */
export const ITERATIVE_STRATEGIES: ExecutionStrategy[] = ['planning', 'research', 'custom'];

/**
 * Checks if a strategy is iterative (supports max iterations).
 *
 * @param strategy - Execution strategy to check
 * @returns True if strategy supports max iterations
 */
export function isIterativeStrategy(strategy: ExecutionStrategy): boolean {
  return ITERATIVE_STRATEGIES.includes(strategy);
}

/**
 * Validates max iterations value.
 *
 * @param value - Value to validate (null means auto/unlimited)
 * @param min - Minimum allowed value
 * @param max - Maximum allowed value
 * @returns Error message if invalid, null if valid
 */
export function validateMaxIterations(
  value: number | null,
  min: number,
  max: number,
): string | null {
  if (value === null) {
    return null; // null means auto/unlimited, which is valid
  }

  if (!Number.isInteger(value)) {
    return format(t`Max iterations must be a whole number`);
  }

  // Bounds are pre-formatted so English keeps its ungrouped digits.
  if (value < min) {
    const minimum = String(min);
    return format(
      t({
        comment: 'minimum: the smallest allowed iteration count',
      })`Max iterations must be at least ${minimum}`,
    );
  }

  if (value > max) {
    const maximum = String(max);
    return format(
      t({
        comment: 'maximum: the largest allowed iteration count',
      })`Max iterations must be at most ${maximum}`,
    );
  }

  return null;
}

/**
 * Validates session timeout value.
 *
 * @param value - Value to validate in minutes (null means no timeout)
 * @param min - Minimum allowed value
 * @param max - Maximum allowed value
 * @returns Error message if invalid, null if valid
 */
export function validateSessionTimeout(
  value: number | null,
  min: number,
  max: number,
): string | null {
  if (value === null) {
    return null; // null means no timeout, which is valid
  }

  if (!Number.isInteger(value)) {
    return format(t`Session timeout must be a whole number`);
  }

  if (value < min) {
    const count = min;
    return format(
      tn(
        'Session timeout must be at least {$count} minute',
        'Session timeout must be at least {$count} minutes',
        { count },
        { comment: 'count: the smallest allowed session timeout, in minutes' },
      ),
    );
  }

  if (value > max) {
    // Pre-formatted so English keeps its ungrouped digits (e.g. 1440).
    const maximum = String(max);
    return format(
      t({
        comment: 'maximum: the largest allowed session timeout, in minutes',
      })`Session timeout must be at most ${maximum} minutes`,
    );
  }

  return null;
}

/**
 * Validates target branch name.
 *
 * @param branch - Branch name to validate (null means no target branch)
 * @returns Error message if invalid, null if valid
 */
export function validateTargetBranch(branch: string | null): string | null {
  if (branch === null) {
    return null; // null means no target branch, which is valid
  }

  const trimmed = branch.trim();

  if (trimmed.length === 0) {
    return format(t`Target branch cannot be empty`);
  }

  // Git branch name validation:
  // - Cannot start or end with '/'
  // - Cannot contain '..' or '~' or '^' or ':' or '?' or '*' or '['
  // - Cannot contain consecutive slashes
  // - Cannot end with '.lock'

  if (trimmed.startsWith('/') || trimmed.endsWith('/')) {
    return format(t`Branch name cannot start or end with /`);
  }

  if (trimmed.includes('..')) {
    return format(t`Branch name cannot contain ..`);
  }

  if (/[~^:?*[]/.test(trimmed)) {
    return format(t`Branch name contains invalid characters`);
  }

  if (trimmed.includes('//')) {
    return format(t`Branch name cannot contain consecutive slashes`);
  }

  if (trimmed.endsWith('.lock')) {
    return format(t`Branch name cannot end with .lock`);
  }

  if (trimmed.startsWith('-')) {
    return format(t`Branch name cannot start with -`);
  }

  return null;
}

/**
 * Validates a file path for attachment.
 *
 * @param path - File path to validate
 * @returns Error message if invalid, null if valid
 */
export function validateAttachmentPath(path: string): string | null {
  const trimmed = path.trim();

  if (trimmed.length === 0) {
    return format(t`File path cannot be empty`);
  }

  // Basic path validation - paths should not contain certain characters
  if (/[\0]/.test(trimmed)) {
    return format(t`File path contains invalid characters`);
  }

  return null;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Advanced Options Modal.
 *
 * Manages state for the advanced task launch configuration:
 * - Modal open/close state
 * - Execution strategy selection with dependent field visibility
 * - Max iterations for iterative strategies
 * - Code review toggle and mode
 * - Session timeout configuration
 * - Target branch for delivery
 * - Auto-create PR option
 * - Context attachment management
 * - Field validation
 * - Reset to defaults
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class AdvancedOptionsVM {
  private config: AdvancedOptionsConfig;
  private _isOpen: boolean = false;
  private _executionStrategy: ExecutionStrategy;
  private _maxIterations: number | null;
  private _reviewEnabled: boolean;
  private _reviewMode: ReviewMode;
  private _sessionTimeout: number | null;
  private _targetBranch: string | null = null;
  private _createPR: boolean;
  private _contextAttachments: string[] = [];

  // Validation state
  private _maxIterationsError: string | null = null;
  private _sessionTimeoutError: string | null = null;
  private _targetBranchError: string | null = null;
  private _attachmentsError: string | null = null;

  // Configuration limits
  private readonly _minMaxIterations: number;
  private readonly _maxMaxIterations: number;
  private readonly _minSessionTimeout: number;
  private readonly _maxSessionTimeout: number;
  private readonly _maxAttachments: number;

  // Default values for reset
  private readonly _defaultStrategy: ExecutionStrategy;
  private readonly _defaultMaxIterations: number | null;
  private readonly _defaultReviewEnabled: boolean;
  private readonly _defaultReviewMode: ReviewMode;
  private readonly _defaultSessionTimeout: number | null;
  private readonly _defaultCreatePR: boolean;

  /**
   * Creates a new AdvancedOptionsVM instance.
   *
   * @param config - Configuration with defaults and callbacks
   */
  constructor(config: AdvancedOptionsConfig = {}) {
    this.config = config;

    // Store defaults for reset
    this._defaultStrategy = config.defaultStrategy ?? 'auto';
    this._defaultMaxIterations = config.defaultMaxIterations ?? null;
    this._defaultReviewEnabled = config.defaultReviewEnabled ?? false;
    this._defaultReviewMode = config.defaultReviewMode ?? 'sequential';
    this._defaultSessionTimeout = config.defaultSessionTimeout ?? null;
    this._defaultCreatePR = config.defaultCreatePR ?? false;

    // Store limits
    this._minMaxIterations = config.minMaxIterations ?? 1;
    this._maxMaxIterations = config.maxMaxIterations ?? 100;
    this._minSessionTimeout = config.minSessionTimeout ?? 1;
    this._maxSessionTimeout = config.maxSessionTimeout ?? 480;
    this._maxAttachments = config.maxAttachments ?? 50;

    // Initialize with defaults
    this._executionStrategy = this._defaultStrategy;
    this._maxIterations = this._defaultMaxIterations;
    this._reviewEnabled = this._defaultReviewEnabled;
    this._reviewMode = this._defaultReviewMode;
    this._sessionTimeout = this._defaultSessionTimeout;
    this._createPR = this._defaultCreatePR;
  }

  // ---------------------------------------------------------------------------
  // Modal State Management
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the modal is currently open.
   */
  get isOpen(): boolean {
    return this._isOpen;
  }

  /**
   * Opens the modal.
   *
   * Triggers onOpen callback if configured.
   */
  open(): void {
    if (this._isOpen) {
      return;
    }

    this._isOpen = true;

    if (this.config.onOpen) {
      this.config.onOpen();
    }
  }

  /**
   * Closes the modal.
   *
   * Triggers onClose callback if configured.
   * Does not reset form state - use reset() if needed.
   */
  close(): void {
    if (!this._isOpen) {
      return;
    }

    this._isOpen = false;

    if (this.config.onClose) {
      this.config.onClose();
    }
  }

  /**
   * Toggles the modal open/close state.
   */
  toggle(): void {
    if (this._isOpen) {
      this.close();
    } else {
      this.open();
    }
  }

  // ---------------------------------------------------------------------------
  // Execution Strategy Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current execution strategy.
   */
  get executionStrategy(): ExecutionStrategy {
    return this._executionStrategy;
  }

  /**
   * Sets the execution strategy.
   *
   * When switching to a non-iterative strategy, maxIterations is automatically
   * set to null since it's not applicable.
   *
   * @param strategy - New execution strategy
   */
  setStrategy(strategy: ExecutionStrategy): void {
    const validStrategies: ExecutionStrategy[] = [
      'auto',
      'one-off',
      'planning',
      'research',
      'custom',
    ];
    if (!validStrategies.includes(strategy)) {
      throw new Error(`Invalid execution strategy: ${strategy}`);
    }

    const previousStrategy = this._executionStrategy;
    this._executionStrategy = strategy;

    // Clear max iterations if switching to a non-iterative strategy
    if (!isIterativeStrategy(strategy) && isIterativeStrategy(previousStrategy)) {
      this._maxIterations = null;
      this._maxIterationsError = null;
    }

    this.notifyChange();
  }

  /**
   * Whether the current strategy is iterative (supports max iterations).
   */
  get isIterative(): boolean {
    return isIterativeStrategy(this._executionStrategy);
  }

  /**
   * Whether max iterations field should be visible/editable.
   *
   * Only applicable for iterative strategies.
   */
  get showMaxIterations(): boolean {
    return this.isIterative;
  }

  // ---------------------------------------------------------------------------
  // Max Iterations Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the maximum iterations value.
   *
   * null means auto/unlimited (system default).
   */
  get maxIterations(): number | null {
    return this._maxIterations;
  }

  /**
   * Gets the max iterations validation error, if any.
   */
  get maxIterationsError(): string | null {
    return this._maxIterationsError;
  }

  /**
   * Sets the maximum iterations value.
   *
   * Only applicable for iterative strategies.
   *
   * @param value - Max iterations value (null for auto/unlimited)
   */
  setMaxIterations(value: number | null): void {
    // Only allow setting max iterations for iterative strategies
    if (!this.isIterative) {
      return;
    }

    this._maxIterations = value;
    this._maxIterationsError = validateMaxIterations(
      value,
      this._minMaxIterations,
      this._maxMaxIterations,
    );

    this.notifyChange();
  }

  /**
   * Gets the minimum allowed max iterations value.
   */
  get minMaxIterations(): number {
    return this._minMaxIterations;
  }

  /**
   * Gets the maximum allowed max iterations value.
   */
  get maxMaxIterationsLimit(): number {
    return this._maxMaxIterations;
  }

  /**
   * Whether max iterations has a validation error.
   */
  get hasMaxIterationsError(): boolean {
    return this._maxIterationsError !== null;
  }

  // ---------------------------------------------------------------------------
  // Review Settings Management
  // ---------------------------------------------------------------------------

  /**
   * Gets whether code review is enabled.
   */
  get reviewEnabled(): boolean {
    return this._reviewEnabled;
  }

  /**
   * Sets whether code review is enabled.
   *
   * @param enabled - Whether to enable code review
   */
  setReviewEnabled(enabled: boolean): void {
    this._reviewEnabled = enabled;
    this.notifyChange();
  }

  /**
   * Toggles code review enabled state.
   */
  toggleReviewEnabled(): void {
    this.setReviewEnabled(!this._reviewEnabled);
  }

  /**
   * Gets the current review mode.
   */
  get reviewMode(): ReviewMode {
    return this._reviewMode;
  }

  /**
   * Gets the review mode validation error, if any.
   *
   * Currently always null as review mode has fixed valid options.
   */
  get reviewModeError(): string | null {
    return null;
  }

  /**
   * Sets the review mode.
   *
   * Only meaningful when review is enabled.
   *
   * @param mode - Review mode
   */
  setReviewMode(mode: ReviewMode): void {
    const validModes: ReviewMode[] = ['sequential', 'parallel'];
    if (!validModes.includes(mode)) {
      throw new Error(`Invalid review mode: ${mode}`);
    }

    this._reviewMode = mode;
    this.notifyChange();
  }

  /**
   * Whether review mode field should be visible/editable.
   *
   * Only applicable when review is enabled.
   */
  get showReviewMode(): boolean {
    return this._reviewEnabled;
  }

  // ---------------------------------------------------------------------------
  // Session Timeout Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the session timeout in minutes.
   *
   * null means no timeout.
   */
  get sessionTimeout(): number | null {
    return this._sessionTimeout;
  }

  /**
   * Gets the session timeout validation error, if any.
   */
  get sessionTimeoutError(): string | null {
    return this._sessionTimeoutError;
  }

  /**
   * Sets the session timeout in minutes.
   *
   * @param value - Timeout in minutes (null for no timeout)
   */
  setSessionTimeout(value: number | null): void {
    this._sessionTimeout = value;
    this._sessionTimeoutError = validateSessionTimeout(
      value,
      this._minSessionTimeout,
      this._maxSessionTimeout,
    );

    this.notifyChange();
  }

  /**
   * Gets the minimum allowed session timeout in minutes.
   */
  get minSessionTimeout(): number {
    return this._minSessionTimeout;
  }

  /**
   * Gets the maximum allowed session timeout in minutes.
   */
  get maxSessionTimeoutLimit(): number {
    return this._maxSessionTimeout;
  }

  /**
   * Whether session timeout has a validation error.
   */
  get hasSessionTimeoutError(): boolean {
    return this._sessionTimeoutError !== null;
  }

  // ---------------------------------------------------------------------------
  // Target Branch Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the target branch for delivery.
   *
   * null means no target branch specified.
   */
  get targetBranch(): string | null {
    return this._targetBranch;
  }

  /**
   * Gets the target branch validation error, if any.
   */
  get targetBranchError(): string | null {
    return this._targetBranchError;
  }

  /**
   * Sets the target branch for delivery.
   *
   * @param branch - Target branch name (null to clear)
   */
  setTargetBranch(branch: string | null): void {
    this._targetBranch = branch;
    this._targetBranchError = validateTargetBranch(branch);

    this.notifyChange();
  }

  /**
   * Clears the target branch.
   */
  clearTargetBranch(): void {
    this.setTargetBranch(null);
  }

  /**
   * Whether target branch has a validation error.
   */
  get hasTargetBranchError(): boolean {
    return this._targetBranchError !== null;
  }

  /**
   * Whether a target branch is set.
   */
  get hasTargetBranch(): boolean {
    return this._targetBranch !== null && this._targetBranch.trim().length > 0;
  }

  // ---------------------------------------------------------------------------
  // Create PR Management
  // ---------------------------------------------------------------------------

  /**
   * Gets whether to auto-create PR on completion.
   */
  get createPR(): boolean {
    return this._createPR;
  }

  /**
   * Sets whether to auto-create PR on completion.
   *
   * @param create - Whether to create PR
   */
  setCreatePR(create: boolean): void {
    this._createPR = create;
    this.notifyChange();
  }

  /**
   * Toggles create PR setting.
   */
  toggleCreatePR(): void {
    this.setCreatePR(!this._createPR);
  }

  // ---------------------------------------------------------------------------
  // Context Attachments Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the list of context attachment file paths.
   *
   * Returns a copy to prevent external mutation.
   */
  get contextAttachments(): string[] {
    return [...this._contextAttachments];
  }

  /**
   * Gets the number of context attachments.
   */
  get attachmentCount(): number {
    return this._contextAttachments.length;
  }

  /**
   * Gets the attachments validation error, if any.
   */
  get attachmentsError(): string | null {
    return this._attachmentsError;
  }

  /**
   * Gets the maximum allowed number of attachments.
   */
  get maxAttachments(): number {
    return this._maxAttachments;
  }

  /**
   * Whether attachments are at the maximum limit.
   */
  get isAtMaxAttachments(): boolean {
    return this._contextAttachments.length >= this._maxAttachments;
  }

  /**
   * Whether attachments have a validation error.
   */
  get hasAttachmentsError(): boolean {
    return this._attachmentsError !== null;
  }

  /**
   * Adds a context attachment file path.
   *
   * Validates the path and checks for duplicates and limit.
   *
   * @param path - File path to add
   * @returns True if attachment was added, false if invalid or duplicate
   */
  addAttachment(path: string): boolean {
    const trimmedPath = path.trim();

    // Validate path
    const pathError = validateAttachmentPath(trimmedPath);
    if (pathError !== null) {
      this._attachmentsError = pathError;
      return false;
    }

    // Check for duplicates
    if (this._contextAttachments.includes(trimmedPath)) {
      this._attachmentsError = format(t`File is already attached`);
      return false;
    }

    // Check limit
    if (this._contextAttachments.length >= this._maxAttachments) {
      const count = this._maxAttachments;
      this._attachmentsError = format(
        tn(
          'Maximum {$count} attachments allowed',
          'Maximum {$count} attachments allowed',
          { count },
          {
            comment: 'count: the largest number of files that can be attached',
          },
        ),
      );
      return false;
    }

    this._contextAttachments.push(trimmedPath);
    this._attachmentsError = null;

    this.notifyChange();
    return true;
  }

  /**
   * Removes a context attachment file path.
   *
   * @param path - File path to remove
   * @returns True if attachment was removed, false if not found
   */
  removeAttachment(path: string): boolean {
    const index = this._contextAttachments.indexOf(path);
    if (index === -1) {
      return false;
    }

    this._contextAttachments.splice(index, 1);
    this._attachmentsError = null;

    this.notifyChange();
    return true;
  }

  /**
   * Checks if a file path is already attached.
   *
   * @param path - File path to check
   * @returns True if file is attached
   */
  isAttached(path: string): boolean {
    return this._contextAttachments.includes(path);
  }

  /**
   * Clears all context attachments.
   */
  clearAttachments(): void {
    if (this._contextAttachments.length === 0) {
      return;
    }

    this._contextAttachments = [];
    this._attachmentsError = null;

    this.notifyChange();
  }

  /**
   * Reorders an attachment by moving it to a new index.
   *
   * @param fromIndex - Current index of the attachment
   * @param toIndex - New index for the attachment
   * @returns True if reorder was successful
   */
  reorderAttachment(fromIndex: number, toIndex: number): boolean {
    if (fromIndex < 0 || fromIndex >= this._contextAttachments.length) {
      return false;
    }

    if (toIndex < 0 || toIndex >= this._contextAttachments.length) {
      return false;
    }

    if (fromIndex === toIndex) {
      return true; // No-op but considered successful
    }

    // We've validated fromIndex is within bounds, so splice will always return exactly 1 element
    const removed = this._contextAttachments.splice(fromIndex, 1)[0]!;
    this._contextAttachments.splice(toIndex, 0, removed);

    this.notifyChange();
    return true;
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Gets the complete validation state.
   */
  get validation(): AdvancedOptionsValidation {
    return {
      maxIterationsError: this._maxIterationsError,
      sessionTimeoutError: this._sessionTimeoutError,
      targetBranchError: this._targetBranchError,
      attachmentsError: this._attachmentsError,
    };
  }

  /**
   * Whether the entire form is valid.
   *
   * Checks all validation errors.
   */
  get isValid(): boolean {
    return (
      this._maxIterationsError === null &&
      this._sessionTimeoutError === null &&
      this._targetBranchError === null &&
      this._attachmentsError === null
    );
  }

  /**
   * Whether the form has any validation errors.
   */
  get hasErrors(): boolean {
    return !this.isValid;
  }

  /**
   * Validates all fields and returns whether valid.
   *
   * Re-runs validation for all fields.
   *
   * @returns True if all fields are valid
   */
  validate(): boolean {
    // Validate max iterations only for iterative strategies
    if (this.isIterative) {
      this._maxIterationsError = validateMaxIterations(
        this._maxIterations,
        this._minMaxIterations,
        this._maxMaxIterations,
      );
    } else {
      this._maxIterationsError = null;
    }

    this._sessionTimeoutError = validateSessionTimeout(
      this._sessionTimeout,
      this._minSessionTimeout,
      this._maxSessionTimeout,
    );

    this._targetBranchError = validateTargetBranch(this._targetBranch);

    // Attachments error is set when adding, clear it if no longer relevant
    // (cleared on successful operations)

    return this.isValid;
  }

  // ---------------------------------------------------------------------------
  // Reset and Data Management
  // ---------------------------------------------------------------------------

  /**
   * Resets all options to their default values.
   *
   * Does not close the modal.
   */
  reset(): void {
    this._executionStrategy = this._defaultStrategy;
    this._maxIterations = this._defaultMaxIterations;
    this._reviewEnabled = this._defaultReviewEnabled;
    this._reviewMode = this._defaultReviewMode;
    this._sessionTimeout = this._defaultSessionTimeout;
    this._targetBranch = null;
    this._createPR = this._defaultCreatePR;
    this._contextAttachments = [];

    // Clear all validation errors
    this._maxIterationsError = null;
    this._sessionTimeoutError = null;
    this._targetBranchError = null;
    this._attachmentsError = null;

    this.notifyChange();
  }

  /**
   * Gets the current options data as a structured object.
   */
  getOptionsData(): AdvancedOptionsData {
    return {
      executionStrategy: this._executionStrategy,
      maxIterations: this._maxIterations,
      reviewEnabled: this._reviewEnabled,
      reviewMode: this._reviewMode,
      sessionTimeout: this._sessionTimeout,
      targetBranch: this._targetBranch,
      createPR: this._createPR,
      contextAttachments: [...this._contextAttachments],
    };
  }

  /**
   * Loads options from a data object.
   *
   * @param data - Options data to load
   */
  loadOptionsData(data: Partial<AdvancedOptionsData>): void {
    if (data.executionStrategy !== undefined) {
      this._executionStrategy = data.executionStrategy;
    }

    if (data.maxIterations !== undefined) {
      this._maxIterations = data.maxIterations;
    }

    if (data.reviewEnabled !== undefined) {
      this._reviewEnabled = data.reviewEnabled;
    }

    if (data.reviewMode !== undefined) {
      this._reviewMode = data.reviewMode;
    }

    if (data.sessionTimeout !== undefined) {
      this._sessionTimeout = data.sessionTimeout;
    }

    if (data.targetBranch !== undefined) {
      this._targetBranch = data.targetBranch;
    }

    if (data.createPR !== undefined) {
      this._createPR = data.createPR;
    }

    if (data.contextAttachments !== undefined) {
      this._contextAttachments = [...data.contextAttachments];
    }

    // Validate after loading
    this.validate();
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Summary of current options for display.
   *
   * Returns a human-readable status string.
   */
  get optionsSummary(): string {
    const parts: string[] = [];

    // Strategy
    parts.push(this._executionStrategy);

    // Max iterations for iterative strategies
    if (this.isIterative && this._maxIterations !== null) {
      const count = this._maxIterations;
      // English always says "iterations"; translations may inflect.
      parts.push(
        format(
          tn(
            '{$count} iterations',
            '{$count} iterations',
            { count },
            {
              comment: 'count: the maximum number of iterations of the task',
            },
          ),
        ),
      );
    }

    // Review
    if (this._reviewEnabled) {
      // The mode is a machine value (sequential, parallel), shown as is.
      const mode = this._reviewMode;
      parts.push(
        format(
          t({ comment: 'mode: the review mode key, "sequential" or "parallel"' })`review (${mode})`,
        ),
      );
    }

    // Timeout
    if (this._sessionTimeout !== null) {
      // Pre-formatted so English keeps its ungrouped digits.
      const minutes = String(this._sessionTimeout);
      parts.push(
        format(
          t({
            comment: 'minutes: the session timeout in minutes ("min" abbreviates minutes)',
          })`${minutes}min timeout`,
        ),
      );
    }

    // Target branch
    if (this.hasTargetBranch) {
      parts.push(`→ ${this._targetBranch}`);
    }

    // PR
    if (this._createPR) {
      parts.push(format(t({ comment: 'PR: pull request' })`+ PR`));
    }

    // Attachments
    if (this._contextAttachments.length > 0) {
      const count = this._contextAttachments.length;
      parts.push(
        format(
          tn(
            '{$count} file',
            '{$count} files',
            { count },
            { comment: 'count: the number of attached files' },
          ),
        ),
      );
    }

    return parts.join(' / ');
  }

  /**
   * Whether any options have been modified from defaults.
   */
  get isModified(): boolean {
    return (
      this._executionStrategy !== this._defaultStrategy ||
      this._maxIterations !== this._defaultMaxIterations ||
      this._reviewEnabled !== this._defaultReviewEnabled ||
      this._reviewMode !== this._defaultReviewMode ||
      this._sessionTimeout !== this._defaultSessionTimeout ||
      this._targetBranch !== null ||
      this._createPR !== this._defaultCreatePR ||
      this._contextAttachments.length > 0
    );
  }

  /**
   * Whether all options are at their default values.
   */
  get isDefault(): boolean {
    return !this.isModified;
  }

  // ---------------------------------------------------------------------------
  // Private Methods
  // ---------------------------------------------------------------------------

  /**
   * Notifies callback of options change.
   */
  private notifyChange(): void {
    if (this.config.onChange) {
      this.config.onChange(this.getOptionsData());
    }
  }
}
