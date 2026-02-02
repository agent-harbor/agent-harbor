/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-7: Instructions Card ViewModel
 *
 * Manages user input card state including text, forking position, and submission.
 * The instructions card is where users provide instructions to the active agent
 * during a session.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. External services (submission to server)
 * are expected to be driven externally with results passed back into the ViewModel.
 *
 * **Key Behaviors** (from spec Section 2.4):
 * - Position: Below the Hero Card, or movable for forking
 * - Dragging/positioning the card between events sets the fork point
 * - Events below fork point become "dimmed" (discarded timeline)
 * - Submitting instructions from a fork point creates a new session branch
 *
 * **Submission State Machine**:
 * - idle: Ready for input, no submission in progress
 * - submitting: Request is being sent to server
 * - unconfirmed: Request sent, awaiting server acknowledgment (optimistic UI)
 * - confirmed: Server has acknowledged the submission
 * - error: Submission failed
 *
 * **Forking**:
 * - When position is 'bottom', instructions continue the current timeline
 * - When position is 'forked', forkIndex indicates the point in the timeline
 *   where a new branch will be created (events after forkIndex are discarded)
 *
 * **Agent Override**:
 * - selectedAgents allows overriding the default task agents
 * - Map<model ID, instance count>
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const card = new InstructionsCardVM({
 *   onSubmit: (data) => submitToServer(data),
 *   onCancel: () => handleCancel(),
 *   onFork: (index) => handleForkPositionChange(index),
 * });
 *
 * card.setText('Fix the bug in auth module');
 * card.moveToFork(5);  // Position at index 5 in timeline
 * card.submit();       // Initiates submission
 * // Later, when server responds:
 * card.confirmSubmission();  // or card.failSubmission('Error message')
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Position of the instructions card in the timeline.
 *
 * - bottom: Card is at the bottom of the timeline (continuing current session)
 * - forked: Card is positioned at a specific point to create a fork (new branch)
 */
export type InstructionsCardPosition = 'bottom' | 'forked';

/**
 * Submission state machine states.
 *
 * Semantic enum for submission status - View layer maps to visual indicators.
 *
 * - idle: Ready for input, no submission in progress
 * - submitting: Request is being sent to server
 * - unconfirmed: Request sent, awaiting server acknowledgment (optimistic UI)
 * - confirmed: Server has acknowledged the submission
 * - error: Submission failed
 */
export type SubmissionState = 'idle' | 'submitting' | 'unconfirmed' | 'confirmed' | 'error';

/**
 * Data structure for submission.
 */
export interface InstructionsSubmissionData {
  /** User's instruction text */
  text: string;
  /** Trimmed text (whitespace removed from ends) */
  trimmedText: string;
  /** Position mode */
  position: InstructionsCardPosition;
  /** Fork index if position is 'forked', null otherwise */
  forkIndex: number | null;
  /** Agent selections (model ID -> instance count) */
  agents: Map<string, number>;
  /** Whether this submission creates a new branch */
  createsBranch: boolean;
}

/**
 * Configuration for the InstructionsCardVM.
 */
export interface InstructionsCardConfig {
  /** Callback when instructions are submitted */
  onSubmit?: (data: InstructionsSubmissionData) => void;
  /** Callback when submission is cancelled */
  onCancel?: () => void;
  /** Callback when fork position changes */
  onFork?: (index: number | null) => void;
  /** Callback when text changes */
  onTextChange?: (text: string) => void;
  /** Callback when position changes */
  onPositionChange?: (position: InstructionsCardPosition, forkIndex: number | null) => void;
  /** Callback when agent selection changes */
  onAgentsChange?: (agents: Map<string, number>) => void;
  /** Minimum text length for submission (default: 1) */
  minTextLength?: number;
  /** Maximum text length for validation (default: 100000) */
  maxTextLength?: number;
  /** Default agent selections (inherited from task) */
  defaultAgents?: Map<string, number>;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Validates instruction text.
 *
 * @param text - Text to validate
 * @param minLength - Minimum required length
 * @param maxLength - Maximum allowed length
 * @returns Error message if invalid, null if valid
 */
export function validateInstructionText(
  text: string,
  minLength: number,
  maxLength: number,
): string | null {
  const trimmed = text.trim();

  if (trimmed.length < minLength) {
    if (minLength === 1) {
      return 'Instructions cannot be empty';
    }
    return `Instructions must be at least ${minLength} characters`;
  }

  if (trimmed.length > maxLength) {
    return `Instructions must be at most ${maxLength} characters`;
  }

  return null;
}

/**
 * Checks if text is empty or whitespace-only.
 *
 * @param text - Text to check
 * @returns True if text is empty after trimming
 */
export function isTextEmpty(text: string): boolean {
  return text.trim().length === 0;
}

/**
 * Calculates total agent instances from a selection map.
 *
 * @param agents - Map of model ID to instance count
 * @returns Total number of agent instances
 */
export function calculateTotalAgentInstances(agents: Map<string, number>): number {
  let total = 0;
  for (const count of agents.values()) {
    total += count;
  }
  return total;
}

/**
 * Checks if a submission can be made.
 *
 * @param text - Instruction text
 * @param submissionState - Current submission state
 * @param textError - Current text validation error
 * @returns True if submission is allowed
 */
export function canSubmitInstructions(
  text: string,
  submissionState: SubmissionState,
  textError: string | null,
): boolean {
  // Can't submit if already submitting or in an intermediate state
  if (submissionState === 'submitting' || submissionState === 'unconfirmed') {
    return false;
  }

  // Can't submit with validation errors
  if (textError !== null) {
    return false;
  }

  // Can't submit empty text
  if (isTextEmpty(text)) {
    return false;
  }

  return true;
}

/**
 * Determines if a fork index is valid.
 *
 * @param index - Fork index to validate
 * @param maxIndex - Maximum valid index (exclusive, typically timeline length)
 * @returns True if index is valid for forking
 */
export function isValidForkIndex(index: number, maxIndex: number): boolean {
  return Number.isInteger(index) && index >= 0 && index < maxIndex;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Instructions Card (user input).
 *
 * Manages state for the user input card:
 * - Text input with validation
 * - Position (bottom of timeline or forked)
 * - Fork index for branching
 * - Agent selection override
 * - Submission state machine with optimistic UI support
 * - Cancel functionality
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (colors, styling, dimming).
 */
export class InstructionsCardVM {
  private config: InstructionsCardConfig;

  private _text: string = '';
  private _textError: string | null = null;
  private _position: InstructionsCardPosition = 'bottom';
  private _forkIndex: number | null = null;
  private _selectedAgents: Map<string, number>;
  private _submissionState: SubmissionState = 'idle';
  private _submissionError: string | null = null;
  private _pendingSubmissionId: string | null = null;
  private readonly _minTextLength: number;
  private readonly _maxTextLength: number;

  /**
   * Creates a new InstructionsCardVM instance.
   *
   * @param config - Configuration with callbacks and settings
   */
  constructor(config: InstructionsCardConfig = {}) {
    this.config = config;
    this._minTextLength = config.minTextLength ?? 1;
    this._maxTextLength = config.maxTextLength ?? 100000;
    this._selectedAgents = config.defaultAgents ? new Map(config.defaultAgents) : new Map();
  }

  // ---------------------------------------------------------------------------
  // Text Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current instruction text.
   */
  get text(): string {
    return this._text;
  }

  /**
   * Gets the trimmed instruction text.
   */
  get trimmedText(): string {
    return this._text.trim();
  }

  /**
   * Gets the text validation error, if any.
   */
  get textError(): string | null {
    return this._textError;
  }

  /**
   * Gets the current text length.
   */
  get textLength(): number {
    return this._text.length;
  }

  /**
   * Gets the trimmed text length.
   */
  get trimmedTextLength(): number {
    return this._text.trim().length;
  }

  /**
   * Gets the minimum text length.
   */
  get minTextLength(): number {
    return this._minTextLength;
  }

  /**
   * Gets the maximum text length.
   */
  get maxTextLength(): number {
    return this._maxTextLength;
  }

  /**
   * Whether the text is empty (after trimming).
   */
  get isEmpty(): boolean {
    return isTextEmpty(this._text);
  }

  /**
   * Whether the text is at the maximum length.
   */
  get isAtMaxLength(): boolean {
    return this._text.length >= this._maxTextLength;
  }

  /**
   * Whether the text has validation errors.
   */
  get hasTextError(): boolean {
    return this._textError !== null;
  }

  /**
   * Sets the instruction text.
   *
   * Validates the text and triggers the onTextChange callback.
   *
   * @param text - New instruction text
   */
  setText(text: string): void {
    this._text = text;
    this._textError = validateInstructionText(
      text,
      this._minTextLength,
      this._maxTextLength,
    );

    if (this.config.onTextChange) {
      this.config.onTextChange(text);
    }
  }

  /**
   * Clears the instruction text.
   */
  clearText(): void {
    this.setText('');
  }

  /**
   * Appends text to the current instructions.
   *
   * @param additionalText - Text to append
   */
  appendText(additionalText: string): void {
    this.setText(this._text + additionalText);
  }

  // ---------------------------------------------------------------------------
  // Position Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current position of the card.
   */
  get position(): InstructionsCardPosition {
    return this._position;
  }

  /**
   * Gets the fork index (null if position is 'bottom').
   */
  get forkIndex(): number | null {
    return this._forkIndex;
  }

  /**
   * Whether the card is positioned at the bottom of the timeline.
   */
  get isAtBottom(): boolean {
    return this._position === 'bottom';
  }

  /**
   * Whether the card is positioned for forking.
   */
  get isForked(): boolean {
    return this._position === 'forked';
  }

  /**
   * Whether submitting will create a new branch.
   */
  get createsBranch(): boolean {
    return this._position === 'forked' && this._forkIndex !== null;
  }

  /**
   * Moves the card to a fork position in the timeline.
   *
   * @param index - The index in the timeline where the fork should occur
   */
  moveToFork(index: number): void {
    // Validate index (basic validation - View layer should provide valid maxIndex)
    if (!Number.isInteger(index) || index < 0) {
      return;
    }

    this._position = 'forked';
    this._forkIndex = index;

    if (this.config.onFork) {
      this.config.onFork(index);
    }

    if (this.config.onPositionChange) {
      this.config.onPositionChange('forked', index);
    }
  }

  /**
   * Moves the card back to the bottom of the timeline.
   *
   * Clears any fork position.
   */
  moveToBottom(): void {
    const wasForked = this._position === 'forked';

    this._position = 'bottom';
    this._forkIndex = null;

    if (wasForked) {
      if (this.config.onFork) {
        this.config.onFork(null);
      }

      if (this.config.onPositionChange) {
        this.config.onPositionChange('bottom', null);
      }
    }
  }

  /**
   * Sets the position directly.
   *
   * @param position - Target position
   * @param forkIndex - Fork index (required if position is 'forked')
   */
  setPosition(position: InstructionsCardPosition, forkIndex?: number): void {
    if (position === 'bottom') {
      this.moveToBottom();
    } else if (position === 'forked' && forkIndex !== undefined) {
      this.moveToFork(forkIndex);
    }
  }

  // ---------------------------------------------------------------------------
  // Agent Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the selected agents with their instance counts.
   *
   * Returns a copy to prevent external mutation.
   */
  get selectedAgents(): Map<string, number> {
    return new Map(this._selectedAgents);
  }

  /**
   * Gets the total number of agent instances selected.
   */
  get totalAgentInstances(): number {
    return calculateTotalAgentInstances(this._selectedAgents);
  }

  /**
   * Gets the number of distinct models selected.
   */
  get selectedModelCount(): number {
    return this._selectedAgents.size;
  }

  /**
   * Whether any agents are selected.
   */
  get hasAgents(): boolean {
    return this._selectedAgents.size > 0 && this.totalAgentInstances > 0;
  }

  /**
   * Whether the agent selection has been overridden from defaults.
   */
  get hasAgentOverride(): boolean {
    if (!this.config.defaultAgents) {
      return this._selectedAgents.size > 0;
    }

    // Compare with default agents
    if (this._selectedAgents.size !== this.config.defaultAgents.size) {
      return true;
    }

    for (const [model, count] of this._selectedAgents) {
      if (this.config.defaultAgents.get(model) !== count) {
        return true;
      }
    }

    return false;
  }

  /**
   * Sets the selected agents.
   *
   * @param agents - Map of model ID to instance count
   */
  setAgents(agents: Map<string, number>): void {
    this._selectedAgents = new Map(agents);

    if (this.config.onAgentsChange) {
      this.config.onAgentsChange(new Map(agents));
    }
  }

  /**
   * Sets the instance count for a specific model.
   *
   * @param modelId - Model identifier
   * @param count - Number of instances (0 to remove)
   */
  setAgentCount(modelId: string, count: number): void {
    if (count <= 0) {
      this._selectedAgents.delete(modelId);
    } else {
      this._selectedAgents.set(modelId, count);
    }

    if (this.config.onAgentsChange) {
      this.config.onAgentsChange(new Map(this._selectedAgents));
    }
  }

  /**
   * Increments the instance count for a model.
   *
   * @param modelId - Model identifier
   * @param amount - Amount to increment (default: 1)
   */
  incrementAgentCount(modelId: string, amount: number = 1): void {
    const current = this._selectedAgents.get(modelId) ?? 0;
    this.setAgentCount(modelId, current + amount);
  }

  /**
   * Decrements the instance count for a model.
   *
   * Won't go below 0.
   *
   * @param modelId - Model identifier
   * @param amount - Amount to decrement (default: 1)
   */
  decrementAgentCount(modelId: string, amount: number = 1): void {
    const current = this._selectedAgents.get(modelId) ?? 0;
    this.setAgentCount(modelId, Math.max(0, current - amount));
  }

  /**
   * Resets agent selection to defaults.
   */
  resetAgents(): void {
    this._selectedAgents = this.config.defaultAgents
      ? new Map(this.config.defaultAgents)
      : new Map();

    if (this.config.onAgentsChange) {
      this.config.onAgentsChange(new Map(this._selectedAgents));
    }
  }

  /**
   * Clears all agent selections.
   */
  clearAgents(): void {
    this._selectedAgents = new Map();

    if (this.config.onAgentsChange) {
      this.config.onAgentsChange(new Map());
    }
  }

  // ---------------------------------------------------------------------------
  // Submission State Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current submission state.
   */
  get submissionState(): SubmissionState {
    return this._submissionState;
  }

  /**
   * Gets the submission error message, if any.
   */
  get submissionError(): string | null {
    return this._submissionError;
  }

  /**
   * Whether the card is currently submitting.
   */
  get isSubmitting(): boolean {
    return this._submissionState === 'submitting';
  }

  /**
   * Whether waiting for server confirmation (optimistic UI state).
   */
  get isUnconfirmed(): boolean {
    return this._submissionState === 'unconfirmed';
  }

  /**
   * Whether the submission has been confirmed.
   */
  get isConfirmed(): boolean {
    return this._submissionState === 'confirmed';
  }

  /**
   * Whether the submission failed.
   */
  get hasSubmissionError(): boolean {
    return this._submissionState === 'error';
  }

  /**
   * Whether the card is idle (ready for input).
   */
  get isIdle(): boolean {
    return this._submissionState === 'idle';
  }

  /**
   * Whether a submission is in progress (submitting or unconfirmed).
   */
  get isSubmissionInProgress(): boolean {
    return this._submissionState === 'submitting' || this._submissionState === 'unconfirmed';
  }

  /**
   * Whether submission is allowed in the current state.
   */
  get canSubmit(): boolean {
    return canSubmitInstructions(this._text, this._submissionState, this._textError);
  }

  /**
   * Gets the pending submission ID.
   *
   * Used for tracking optimistic UI updates.
   */
  get pendingSubmissionId(): string | null {
    return this._pendingSubmissionId;
  }

  /**
   * Submits the instructions.
   *
   * Validates the input and transitions to 'submitting' state.
   * Triggers the onSubmit callback if configured.
   *
   * @returns True if submission was initiated, false if validation failed or already submitting
   */
  submit(): boolean {
    if (!this.canSubmit) {
      return false;
    }

    // Generate a submission ID for tracking
    this._pendingSubmissionId = generateSubmissionId();
    this._submissionState = 'submitting';
    this._submissionError = null;

    if (this.config.onSubmit) {
      this.config.onSubmit(this.getSubmissionData());
    }

    return true;
  }

  /**
   * Marks the submission as sent (waiting for confirmation).
   *
   * Transitions from 'submitting' to 'unconfirmed'.
   * Used for optimistic UI - the instruction appears in the timeline
   * but is marked as unconfirmed until server acknowledges.
   */
  markUnconfirmed(): void {
    if (this._submissionState !== 'submitting') {
      return;
    }

    this._submissionState = 'unconfirmed';
  }

  /**
   * Confirms the submission.
   *
   * Transitions to 'confirmed' state and clears the input.
   * Typically called when the server acknowledges receipt.
   */
  confirmSubmission(): void {
    if (this._submissionState !== 'submitting' && this._submissionState !== 'unconfirmed') {
      return;
    }

    this._submissionState = 'confirmed';
    this._submissionError = null;

    // Clear the input after successful submission
    this._text = '';
    this._textError = null;
    this._pendingSubmissionId = null;

    // Reset position to bottom after successful submission
    this._position = 'bottom';
    this._forkIndex = null;
  }

  /**
   * Marks the submission as failed.
   *
   * Transitions to 'error' state.
   *
   * @param error - Error message describing the failure
   */
  failSubmission(error?: string): void {
    if (
      this._submissionState !== 'submitting' &&
      this._submissionState !== 'unconfirmed'
    ) {
      return;
    }

    this._submissionState = 'error';
    this._submissionError = error ?? 'Failed to submit instructions';
    this._pendingSubmissionId = null;
  }

  /**
   * Resets the submission state to idle.
   *
   * Can be used after an error to allow retry, or after confirmation
   * to prepare for new input.
   */
  resetSubmissionState(): void {
    this._submissionState = 'idle';
    this._submissionError = null;
    this._pendingSubmissionId = null;
  }

  /**
   * Retries a failed submission.
   *
   * Only works if the current state is 'error'.
   *
   * @returns True if retry was initiated, false if not in error state
   */
  retry(): boolean {
    if (this._submissionState !== 'error') {
      return false;
    }

    this.resetSubmissionState();
    return this.submit();
  }

  // ---------------------------------------------------------------------------
  // Cancel
  // ---------------------------------------------------------------------------

  /**
   * Cancels the current operation.
   *
   * - If submitting: Cancels the submission
   * - If forked: Returns to bottom position
   * - If has text: Clears the text
   *
   * Triggers the onCancel callback if configured.
   */
  cancel(): void {
    // Cancel any in-progress submission
    if (this.isSubmissionInProgress) {
      this._submissionState = 'idle';
      this._submissionError = null;
      this._pendingSubmissionId = null;
    }

    // Clear error state
    if (this._submissionState === 'error') {
      this._submissionState = 'idle';
      this._submissionError = null;
    }

    // Reset to bottom position
    if (this._position === 'forked') {
      this.moveToBottom();
    }

    // Clear text
    if (this._text.length > 0) {
      this.clearText();
    }

    if (this.config.onCancel) {
      this.config.onCancel();
    }
  }

  // ---------------------------------------------------------------------------
  // Data Access
  // ---------------------------------------------------------------------------

  /**
   * Gets the submission data for the current state.
   */
  getSubmissionData(): InstructionsSubmissionData {
    return {
      text: this._text,
      trimmedText: this._text.trim(),
      position: this._position,
      forkIndex: this._forkIndex,
      agents: new Map(this._selectedAgents),
      createsBranch: this.createsBranch,
    };
  }

  /**
   * Resets all state to initial values.
   */
  reset(): void {
    this._text = '';
    this._textError = null;
    this._position = 'bottom';
    this._forkIndex = null;
    this._selectedAgents = this.config.defaultAgents
      ? new Map(this.config.defaultAgents)
      : new Map();
    this._submissionState = 'idle';
    this._submissionError = null;
    this._pendingSubmissionId = null;
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];

    if (this._text.trim().length > 0) {
      const preview =
        this._text.trim().length > 20
          ? this._text.trim().substring(0, 20) + '...'
          : this._text.trim();
      parts.push(`"${preview}"`);
    }

    parts.push(`position: ${this._position}`);

    if (this._forkIndex !== null) {
      parts.push(`fork: ${this._forkIndex}`);
    }

    parts.push(`state: ${this._submissionState}`);

    if (this._selectedAgents.size > 0) {
      parts.push(`agents: ${this.totalAgentInstances}`);
    }

    return parts.join(' | ');
  }

  /**
   * Whether the card has any content (text, fork position, or agent override).
   */
  get hasContent(): boolean {
    return !this.isEmpty || this.isForked || this.hasAgentOverride;
  }

  /**
   * Whether there are unsaved changes (text entered but not submitted).
   */
  get hasUnsavedChanges(): boolean {
    return !this.isEmpty && this._submissionState === 'idle';
  }
}

// =============================================================================
// Private Helper Functions
// =============================================================================

/**
 * Generates a unique submission ID.
 *
 * Uses timestamp + random suffix for uniqueness.
 */
function generateSubmissionId(): string {
  return `sub-${Date.now()}-${Math.random().toString(36).substring(2, 9)}`;
}
