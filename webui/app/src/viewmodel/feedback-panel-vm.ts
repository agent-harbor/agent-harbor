/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-11: Feedback Panel ViewModel
 *
 * Handles active feedback request display and response submission. The feedback
 * panel allows users to respond to agent-initiated questions during task execution.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. External services (submission to server)
 * are expected to be driven externally with results passed back into the ViewModel.
 *
 * **Key Behaviors** (from spec Section 3.4):
 * - Feedback types: question (text input), options (radio/checkbox), confirmation (yes/no),
 *   information (acknowledge)
 * - Expiry countdown display showing time remaining
 * - Rich content viewing (opens in new tab/iframe) - URL provided by contentUrl
 * - Submission state management with validation
 * - Optional comment field for additional context
 *
 * **Feedback Types** (from Long-Horizon-Task-Execution.md):
 * - `question`: Free-form text question with text response
 * - `options`: Multiple choice selection with option IDs response
 * - `confirmation`: Yes/No decision with boolean response
 * - `information`: Informational message with acknowledgment only
 *
 * **Submission State Machine**:
 * - idle: Ready for input, no submission in progress
 * - submitting: Request is being sent to server
 * - submitted: Successfully submitted (panel typically closes)
 * - error: Submission failed
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const panel = new FeedbackPanelVM({
 *   onSubmit: (response) => submitToServer(response),
 *   onClose: () => handleClose(),
 *   onViewRichContent: (url) => openInNewTab(url),
 * });
 *
 * panel.open({
 *   feedbackId: 'fb-123',
 *   feedbackType: 'options',
 *   question: 'Which authentication method should we use?',
 *   options: [
 *     { id: 'jwt', label: 'JWT Tokens', description: 'Stateless, good for APIs' },
 *     { id: 'sessions', label: 'Session Cookies', description: 'Traditional approach' },
 *   ],
 *   hasRichContent: true,
 *   contentUrl: '/api/v1/tasks/task-1/feedback/fb-123/',
 *   expiresAt: new Date(Date.now() + 24 * 60 * 60 * 1000), // 24h from now
 * });
 *
 * panel.selectOption('jwt');
 * panel.setComment('JWT is better for our mobile app plans');
 * panel.submit();
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Feedback request type determining the UI and response format.
 *
 * Semantic enum - View layer maps to appropriate input controls:
 * - question: Free-form text input field
 * - options: Radio buttons (single select) or checkboxes (multi select)
 * - confirmation: Yes/No buttons
 * - information: Acknowledge button only
 */
export type FeedbackType = 'question' | 'options' | 'confirmation' | 'information';

/**
 * Submission state machine states.
 *
 * - idle: Ready for input, no submission in progress
 * - submitting: Request is being sent to server
 * - submitted: Successfully submitted
 * - error: Submission failed
 */
export type FeedbackSubmissionState = 'idle' | 'submitting' | 'submitted' | 'error';

/**
 * A single selectable option for 'options' type feedback.
 */
export interface FeedbackOption {
  /** Unique identifier for the option */
  id: string;
  /** Display label for the option */
  label: string;
  /** Optional description providing more context */
  description?: string;
}

/**
 * Data structure for opening the feedback panel.
 */
export interface FeedbackPanelOpenData {
  /** Unique identifier for this feedback request */
  feedbackId: string;
  /** Type of feedback determining the UI */
  feedbackType: FeedbackType;
  /** The question or message to display */
  question: string;
  /** Options for 'options' type feedback */
  options?: FeedbackOption[];
  /** Whether rich HTML content is available */
  hasRichContent?: boolean;
  /** URL to the rich content (served by API) */
  contentUrl?: string | null;
  /** When the feedback request expires (null = no expiry) */
  expiresAt?: Date | null;
  /** Whether multiple options can be selected (for 'options' type) */
  allowMultipleSelection?: boolean;
  /** Task ID this feedback belongs to */
  taskId?: string;
  /** Task name for context */
  taskName?: string;
}

/**
 * Response data structure for submission.
 */
export interface FeedbackResponse {
  /** The feedback request ID being responded to */
  feedbackId: string;
  /** Type of feedback (determines which response fields are used) */
  feedbackType: FeedbackType;
  /** Selected option IDs (for 'options' type) */
  selectedOptionIds: string[];
  /** Text response (for 'question' type) */
  textResponse: string;
  /** Confirmation response (for 'confirmation' type) */
  confirmed: boolean | null;
  /** Optional comment/explanation */
  comment: string;
  /** Timestamp of submission */
  submittedAt: Date;
}

/**
 * Configuration for the FeedbackPanelVM.
 */
export interface FeedbackPanelConfig {
  /** Callback when response is submitted */
  onSubmit?: (response: FeedbackResponse) => void;
  /** Callback when panel is closed (cancelled or after submission) */
  onClose?: () => void;
  /** Callback when rich content should be viewed */
  onViewRichContent?: (url: string) => void;
  /** Callback when text response changes */
  onTextResponseChange?: (text: string) => void;
  /** Callback when option selection changes */
  onOptionSelectionChange?: (selectedIds: Set<string>) => void;
  /** Callback when comment changes */
  onCommentChange?: (comment: string) => void;
  /** Callback when time remaining updates (for countdown display) */
  onTimeRemainingChange?: (timeRemaining: number) => void;
  /** Minimum text length for 'question' type (default: 1) */
  minTextLength?: number;
  /** Maximum text length (default: 10000) */
  maxTextLength?: number;
  /** Maximum comment length (default: 2000) */
  maxCommentLength?: number;
}

// =============================================================================
// Constants
// =============================================================================

/** Default minimum text length for question responses */
const DEFAULT_MIN_TEXT_LENGTH = 1;

/** Default maximum text length for responses */
const DEFAULT_MAX_TEXT_LENGTH = 10000;

/** Default maximum comment length */
const DEFAULT_MAX_COMMENT_LENGTH = 2000;

/** All valid feedback types */
export const ALL_FEEDBACK_TYPES: readonly FeedbackType[] = [
  'question',
  'options',
  'confirmation',
  'information',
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
 * Validates text response for 'question' type feedback.
 *
 * @param text - Text to validate
 * @param minLength - Minimum required length
 * @param maxLength - Maximum allowed length
 * @returns Error message if invalid, null if valid
 */
export function validateTextResponse(
  text: string,
  minLength: number,
  maxLength: number,
): string | null {
  const trimmed = text.trim();

  if (trimmed.length < minLength) {
    if (minLength === 1) {
      return 'Response cannot be empty';
    }
    return `Response must be at least ${minLength} characters`;
  }

  if (trimmed.length > maxLength) {
    return `Response must be at most ${maxLength} characters`;
  }

  return null;
}

/**
 * Validates that at least one option is selected for 'options' type feedback.
 *
 * @param selectedIds - Set of selected option IDs
 * @param availableOptions - List of available options
 * @returns Error message if invalid, null if valid
 */
export function validateOptionSelection(
  selectedIds: Set<string>,
  availableOptions: FeedbackOption[],
): string | null {
  if (selectedIds.size === 0) {
    return 'Please select at least one option';
  }

  // Validate that all selected IDs are valid
  const availableIds = new Set(availableOptions.map((o) => o.id));
  for (const id of selectedIds) {
    if (!availableIds.has(id)) {
      return `Invalid option selected: ${id}`;
    }
  }

  return null;
}

/**
 * Validates confirmation response.
 *
 * @param confirmed - Confirmation value
 * @returns Error message if invalid, null if valid
 */
export function validateConfirmation(confirmed: boolean | null): string | null {
  if (confirmed === null) {
    return 'Please confirm or deny';
  }
  return null;
}

/**
 * Validates comment text.
 *
 * @param comment - Comment to validate
 * @param maxLength - Maximum allowed length
 * @returns Error message if invalid, null if valid
 */
export function validateComment(comment: string, maxLength: number): string | null {
  if (comment.length > maxLength) {
    return `Comment must be at most ${maxLength} characters`;
  }
  return null;
}

/**
 * Checks if a response can be submitted based on feedback type and current state.
 *
 * @param feedbackType - Type of feedback
 * @param textResponse - Current text response
 * @param selectedOptionIds - Currently selected options
 * @param confirmed - Confirmation state
 * @param submissionState - Current submission state
 * @param validationError - Current validation error
 * @returns True if submission is allowed
 */
export function canSubmitFeedback(
  feedbackType: FeedbackType,
  textResponse: string,
  selectedOptionIds: Set<string>,
  confirmed: boolean | null,
  submissionState: FeedbackSubmissionState,
  validationError: string | null,
): boolean {
  // Can't submit if already submitting or submitted
  if (submissionState === 'submitting' || submissionState === 'submitted') {
    return false;
  }

  // Can't submit with validation errors
  if (validationError !== null) {
    return false;
  }

  switch (feedbackType) {
    case 'question':
      return textResponse.trim().length > 0;
    case 'options':
      return selectedOptionIds.size > 0;
    case 'confirmation':
      return confirmed !== null;
    case 'information':
      // Information type can always be acknowledged
      return true;
    default:
      return false;
  }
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
 * - Less than 1 day: "Xh Ym"
 * - 1 day or more: "Xd Yh"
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

  const minutes = totalMinutes % 60;
  const hours = totalHours % 24;

  // Less than 1 minute: show seconds
  if (totalMinutes === 0) {
    return `${totalSeconds}s`;
  }

  // Less than 1 hour: show minutes only
  if (totalHours === 0) {
    return `${totalMinutes}m`;
  }

  // Less than 1 day: show hours and minutes
  if (totalDays === 0) {
    return `${totalHours}h ${minutes}m`;
  }

  // 1 day or more: show days and hours
  return `${totalDays}d ${hours}h`;
}

/**
 * Checks if the feedback has expired.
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
 * Creates a deep copy of a FeedbackOption.
 *
 * @param option - Option to copy
 * @returns A new FeedbackOption with the same values
 */
export function cloneFeedbackOption(option: FeedbackOption): FeedbackOption {
  return {
    id: option.id,
    label: option.label,
    ...(option.description !== undefined && { description: option.description }),
  };
}

/**
 * Gets the submit button text based on feedback type.
 *
 * @param feedbackType - Type of feedback
 * @returns Appropriate button text
 */
export function getSubmitButtonText(feedbackType: FeedbackType): string {
  switch (feedbackType) {
    case 'question':
      return 'Submit Answer';
    case 'options':
      return 'Submit Selection';
    case 'confirmation':
      return 'Confirm';
    case 'information':
      return 'Acknowledge';
    default:
      return 'Submit';
  }
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Feedback Panel.
 *
 * Manages state for the feedback panel:
 * - Panel visibility (open/close)
 * - Feedback request data (type, question, options)
 * - User response state (text, selected options, confirmation)
 * - Expiry countdown
 * - Submission state machine
 * - Rich content viewing
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (colors, styling, icons).
 */
export class FeedbackPanelVM {
  private config: FeedbackPanelConfig;

  // Panel state
  private _isOpen: boolean = false;

  // Feedback request data
  private _feedbackId: string | null = null;
  private _feedbackType: FeedbackType = 'question';
  private _question: string = '';
  private _options: FeedbackOption[] = [];
  private _hasRichContent: boolean = false;
  private _contentUrl: string | null = null;
  private _expiresAt: Date | null = null;
  private _allowMultipleSelection: boolean = true;
  private _taskId: string | null = null;
  private _taskName: string | null = null;

  // User response state
  private _selectedOptionIds: Set<string> = new Set();
  private _textResponse: string = '';
  private _comment: string = '';
  private _confirmed: boolean | null = null;

  // Validation
  private _validationError: string | null = null;
  private _commentError: string | null = null;

  // Submission state
  private _submissionState: FeedbackSubmissionState = 'idle';
  private _submissionError: string | null = null;

  // Time tracking
  private _timeRemaining: number = -1;
  private _lastTimeUpdate: number = 0;

  // Configuration limits
  private readonly _minTextLength: number;
  private readonly _maxTextLength: number;
  private readonly _maxCommentLength: number;

  /**
   * Creates a new FeedbackPanelVM instance.
   *
   * @param config - Configuration with callbacks and settings
   */
  constructor(config: FeedbackPanelConfig = {}) {
    this.config = config;
    this._minTextLength = config.minTextLength ?? DEFAULT_MIN_TEXT_LENGTH;
    this._maxTextLength = config.maxTextLength ?? DEFAULT_MAX_TEXT_LENGTH;
    this._maxCommentLength = config.maxCommentLength ?? DEFAULT_MAX_COMMENT_LENGTH;
  }

  // ---------------------------------------------------------------------------
  // Panel State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the panel is open.
   */
  get isOpen(): boolean {
    return this._isOpen;
  }

  /**
   * Gets whether the panel is closed.
   */
  get isClosed(): boolean {
    return !this._isOpen;
  }

  /**
   * Opens the feedback panel with the given data.
   *
   * @param data - Feedback request data
   */
  open(data: FeedbackPanelOpenData): void {
    // Reset state
    this.resetResponseState();
    this._submissionState = 'idle';
    this._submissionError = null;

    // Set feedback data
    this._feedbackId = data.feedbackId;
    this._feedbackType = data.feedbackType;
    this._question = data.question;
    this._options = (data.options ?? []).map(cloneFeedbackOption);
    this._hasRichContent = data.hasRichContent ?? false;
    this._contentUrl = data.contentUrl ?? null;
    this._expiresAt = data.expiresAt ?? null;
    this._allowMultipleSelection = data.allowMultipleSelection ?? true;
    this._taskId = data.taskId ?? null;
    this._taskName = data.taskName ?? null;

    // Initialize time remaining
    this._lastTimeUpdate = Date.now();
    this._timeRemaining = calculateTimeRemaining(this._expiresAt, this._lastTimeUpdate);

    // Open panel
    this._isOpen = true;

    // Trigger initial validation
    this.validate();
  }

  /**
   * Closes the feedback panel.
   *
   * Resets all state and triggers the onClose callback.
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
   * Toggles the panel open/closed state.
   *
   * Note: Opening requires data, so toggle without data only works for closing.
   */
  toggle(): void {
    if (this._isOpen) {
      this.close();
    }
    // Cannot toggle open without data
  }

  // ---------------------------------------------------------------------------
  // Feedback Request Data
  // ---------------------------------------------------------------------------

  /**
   * Gets the current feedback request ID.
   */
  get feedbackId(): string | null {
    return this._feedbackId;
  }

  /**
   * Gets the feedback type.
   */
  get feedbackType(): FeedbackType {
    return this._feedbackType;
  }

  /**
   * Gets the question text.
   */
  get question(): string {
    return this._question;
  }

  /**
   * Gets a copy of the options.
   */
  get options(): FeedbackOption[] {
    return this._options.map(cloneFeedbackOption);
  }

  /**
   * Gets the number of options.
   */
  get optionCount(): number {
    return this._options.length;
  }

  /**
   * Gets whether there are options available.
   */
  get hasOptions(): boolean {
    return this._options.length > 0;
  }

  /**
   * Gets whether rich content is available.
   */
  get hasRichContent(): boolean {
    return this._hasRichContent;
  }

  /**
   * Gets the URL to rich content.
   */
  get contentUrl(): string | null {
    return this._contentUrl;
  }

  /**
   * Gets whether multiple option selection is allowed.
   */
  get allowMultipleSelection(): boolean {
    return this._allowMultipleSelection;
  }

  /**
   * Gets the task ID this feedback belongs to.
   */
  get taskId(): string | null {
    return this._taskId;
  }

  /**
   * Gets the task name for context.
   */
  get taskName(): string | null {
    return this._taskName;
  }

  /**
   * Gets an option by ID.
   *
   * @param optionId - Option ID to find
   * @returns The option, or undefined if not found
   */
  getOption(optionId: string): FeedbackOption | undefined {
    const option = this._options.find((o) => o.id === optionId);
    return option ? cloneFeedbackOption(option) : undefined;
  }

  /**
   * Checks if an option ID exists.
   *
   * @param optionId - Option ID to check
   * @returns True if the option exists
   */
  hasOption(optionId: string): boolean {
    return this._options.some((o) => o.id === optionId);
  }

  // ---------------------------------------------------------------------------
  // Feedback Type Helpers
  // ---------------------------------------------------------------------------

  /**
   * Gets whether this is a 'question' type feedback.
   */
  get isQuestionType(): boolean {
    return this._feedbackType === 'question';
  }

  /**
   * Gets whether this is an 'options' type feedback.
   */
  get isOptionsType(): boolean {
    return this._feedbackType === 'options';
  }

  /**
   * Gets whether this is a 'confirmation' type feedback.
   */
  get isConfirmationType(): boolean {
    return this._feedbackType === 'confirmation';
  }

  /**
   * Gets whether this is an 'information' type feedback.
   */
  get isInformationType(): boolean {
    return this._feedbackType === 'information';
  }

  /**
   * Gets whether text input is expected (question type).
   */
  get expectsTextInput(): boolean {
    return this._feedbackType === 'question';
  }

  /**
   * Gets whether option selection is expected.
   */
  get expectsOptionSelection(): boolean {
    return this._feedbackType === 'options';
  }

  /**
   * Gets whether confirmation is expected.
   */
  get expectsConfirmation(): boolean {
    return this._feedbackType === 'confirmation';
  }

  /**
   * Gets the appropriate submit button text.
   */
  get submitButtonText(): string {
    return getSubmitButtonText(this._feedbackType);
  }

  // ---------------------------------------------------------------------------
  // Option Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the set of selected option IDs.
   *
   * Returns a copy to prevent external mutation.
   */
  get selectedOptionIds(): Set<string> {
    return new Set(this._selectedOptionIds);
  }

  /**
   * Gets the number of selected options.
   */
  get selectedOptionCount(): number {
    return this._selectedOptionIds.size;
  }

  /**
   * Gets whether any options are selected.
   */
  get hasSelectedOptions(): boolean {
    return this._selectedOptionIds.size > 0;
  }

  /**
   * Checks if a specific option is selected.
   *
   * @param optionId - Option ID to check
   * @returns True if the option is selected
   */
  isOptionSelected(optionId: string): boolean {
    return this._selectedOptionIds.has(optionId);
  }

  /**
   * Gets the selected options as FeedbackOption objects.
   */
  get selectedOptions(): FeedbackOption[] {
    return this._options
      .filter((o) => this._selectedOptionIds.has(o.id))
      .map(cloneFeedbackOption);
  }

  /**
   * Selects an option.
   *
   * For single selection (confirmation type or allowMultipleSelection=false),
   * this replaces any existing selection.
   *
   * @param optionId - Option ID to select
   */
  selectOption(optionId: string): void {
    // Validate option exists
    if (!this.hasOption(optionId)) {
      return;
    }

    // Handle single vs multiple selection
    if (!this._allowMultipleSelection || this._feedbackType === 'confirmation') {
      // Single selection - replace
      this._selectedOptionIds = new Set([optionId]);
    } else {
      // Multiple selection - add
      this._selectedOptionIds.add(optionId);
    }

    this.validate();

    if (this.config.onOptionSelectionChange) {
      this.config.onOptionSelectionChange(new Set(this._selectedOptionIds));
    }
  }

  /**
   * Deselects an option.
   *
   * @param optionId - Option ID to deselect
   */
  deselectOption(optionId: string): void {
    if (!this._selectedOptionIds.has(optionId)) {
      return;
    }

    this._selectedOptionIds.delete(optionId);
    this.validate();

    if (this.config.onOptionSelectionChange) {
      this.config.onOptionSelectionChange(new Set(this._selectedOptionIds));
    }
  }

  /**
   * Toggles an option's selection state.
   *
   * @param optionId - Option ID to toggle
   */
  toggleOption(optionId: string): void {
    if (this._selectedOptionIds.has(optionId)) {
      this.deselectOption(optionId);
    } else {
      this.selectOption(optionId);
    }
  }

  /**
   * Clears all option selections.
   */
  clearOptionSelection(): void {
    if (this._selectedOptionIds.size === 0) {
      return;
    }

    this._selectedOptionIds = new Set();
    this.validate();

    if (this.config.onOptionSelectionChange) {
      this.config.onOptionSelectionChange(new Set());
    }
  }

  /**
   * Sets the selected options directly.
   *
   * @param optionIds - Set of option IDs to select
   */
  setSelectedOptions(optionIds: Set<string> | string[]): void {
    const ids = optionIds instanceof Set ? optionIds : new Set(optionIds);

    // Filter to only valid option IDs
    const validIds = new Set<string>();
    for (const id of ids) {
      if (this.hasOption(id)) {
        validIds.add(id);
      }
    }

    // Handle single selection constraint
    if (!this._allowMultipleSelection && validIds.size > 1) {
      // Take only the first one
      const first = validIds.values().next().value;
      this._selectedOptionIds = first ? new Set([first]) : new Set();
    } else {
      this._selectedOptionIds = validIds;
    }

    this.validate();

    if (this.config.onOptionSelectionChange) {
      this.config.onOptionSelectionChange(new Set(this._selectedOptionIds));
    }
  }

  // ---------------------------------------------------------------------------
  // Text Response
  // ---------------------------------------------------------------------------

  /**
   * Gets the current text response.
   */
  get textResponse(): string {
    return this._textResponse;
  }

  /**
   * Gets the trimmed text response.
   */
  get trimmedTextResponse(): string {
    return this._textResponse.trim();
  }

  /**
   * Gets the text response length.
   */
  get textResponseLength(): number {
    return this._textResponse.length;
  }

  /**
   * Gets the trimmed text response length.
   */
  get trimmedTextResponseLength(): number {
    return this._textResponse.trim().length;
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
   * Gets whether the text response is empty.
   */
  get isTextResponseEmpty(): boolean {
    return this._textResponse.trim().length === 0;
  }

  /**
   * Gets whether the text response is at max length.
   */
  get isTextResponseAtMaxLength(): boolean {
    return this._textResponse.length >= this._maxTextLength;
  }

  /**
   * Sets the text response.
   *
   * @param text - New text response
   */
  setTextResponse(text: string): void {
    this._textResponse = text;
    this.validate();

    if (this.config.onTextResponseChange) {
      this.config.onTextResponseChange(text);
    }
  }

  /**
   * Clears the text response.
   */
  clearTextResponse(): void {
    this.setTextResponse('');
  }

  /**
   * Appends text to the response.
   *
   * @param additionalText - Text to append
   */
  appendTextResponse(additionalText: string): void {
    this.setTextResponse(this._textResponse + additionalText);
  }

  // ---------------------------------------------------------------------------
  // Confirmation
  // ---------------------------------------------------------------------------

  /**
   * Gets the confirmation state (true=yes, false=no, null=not answered).
   */
  get confirmed(): boolean | null {
    return this._confirmed;
  }

  /**
   * Gets whether the user confirmed (answered yes).
   */
  get isConfirmed(): boolean {
    return this._confirmed === true;
  }

  /**
   * Gets whether the user denied (answered no).
   */
  get isDenied(): boolean {
    return this._confirmed === false;
  }

  /**
   * Gets whether confirmation has been answered.
   */
  get hasConfirmationAnswer(): boolean {
    return this._confirmed !== null;
  }

  /**
   * Sets confirmation to yes.
   */
  confirm(): void {
    this._confirmed = true;
    this.validate();
  }

  /**
   * Sets confirmation to no.
   */
  deny(): void {
    this._confirmed = false;
    this.validate();
  }

  /**
   * Clears the confirmation state.
   */
  clearConfirmation(): void {
    this._confirmed = null;
    this.validate();
  }

  /**
   * Sets the confirmation value directly.
   *
   * @param value - Confirmation value (true/false/null)
   */
  setConfirmed(value: boolean | null): void {
    this._confirmed = value;
    this.validate();
  }

  // ---------------------------------------------------------------------------
  // Comment
  // ---------------------------------------------------------------------------

  /**
   * Gets the optional comment.
   */
  get comment(): string {
    return this._comment;
  }

  /**
   * Gets the trimmed comment.
   */
  get trimmedComment(): string {
    return this._comment.trim();
  }

  /**
   * Gets the comment length.
   */
  get commentLength(): number {
    return this._comment.length;
  }

  /**
   * Gets the maximum comment length.
   */
  get maxCommentLength(): number {
    return this._maxCommentLength;
  }

  /**
   * Gets whether the comment is empty.
   */
  get isCommentEmpty(): boolean {
    return this._comment.trim().length === 0;
  }

  /**
   * Gets whether the comment is at max length.
   */
  get isCommentAtMaxLength(): boolean {
    return this._comment.length >= this._maxCommentLength;
  }

  /**
   * Gets the comment validation error, if any.
   */
  get commentError(): string | null {
    return this._commentError;
  }

  /**
   * Gets whether the comment has a validation error.
   */
  get hasCommentError(): boolean {
    return this._commentError !== null;
  }

  /**
   * Sets the comment.
   *
   * @param comment - New comment text
   */
  setComment(comment: string): void {
    this._comment = comment;
    this._commentError = validateComment(comment, this._maxCommentLength);

    if (this.config.onCommentChange) {
      this.config.onCommentChange(comment);
    }
  }

  /**
   * Clears the comment.
   */
  clearComment(): void {
    this.setComment('');
  }

  // ---------------------------------------------------------------------------
  // Expiry and Time Remaining
  // ---------------------------------------------------------------------------

  /**
   * Gets the expiry date (null = no expiry).
   */
  get expiresAt(): Date | null {
    return this._expiresAt;
  }

  /**
   * Gets whether there is an expiry.
   */
  get hasExpiry(): boolean {
    return this._expiresAt !== null;
  }

  /**
   * Gets the time remaining in milliseconds (-1 = no expiry, 0 = expired).
   */
  get timeRemaining(): number {
    return this._timeRemaining;
  }

  /**
   * Gets whether the feedback has expired.
   */
  get isExpired(): boolean {
    return this._timeRemaining === 0;
  }

  /**
   * Gets the formatted time remaining string.
   */
  get formattedTimeRemaining(): string {
    return formatTimeRemaining(this._timeRemaining);
  }

  /**
   * Updates the time remaining based on current time.
   *
   * Should be called periodically (e.g., every second) to update countdown.
   *
   * @param now - Current time (defaults to Date.now())
   */
  updateTimeRemaining(now: number = Date.now()): void {
    if (this._expiresAt === null) {
      return;
    }

    const previous = this._timeRemaining;
    this._timeRemaining = calculateTimeRemaining(this._expiresAt, now);
    this._lastTimeUpdate = now;

    if (previous !== this._timeRemaining && this.config.onTimeRemainingChange) {
      this.config.onTimeRemainingChange(this._timeRemaining);
    }
  }

  /**
   * Gets the last time the time remaining was updated.
   */
  get lastTimeUpdate(): number {
    return this._lastTimeUpdate;
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Gets the current validation error (for the response, not comment).
   */
  get validationError(): string | null {
    return this._validationError;
  }

  /**
   * Gets whether there is a validation error.
   */
  get hasValidationError(): boolean {
    return this._validationError !== null;
  }

  /**
   * Gets whether the current response is valid for submission.
   */
  get isValid(): boolean {
    return this._validationError === null && this._commentError === null;
  }

  /**
   * Validates the current response state.
   *
   * Updates the validationError property.
   */
  validate(): void {
    switch (this._feedbackType) {
      case 'question':
        this._validationError = validateTextResponse(
          this._textResponse,
          this._minTextLength,
          this._maxTextLength,
        );
        break;
      case 'options':
        this._validationError = validateOptionSelection(
          this._selectedOptionIds,
          this._options,
        );
        break;
      case 'confirmation':
        this._validationError = validateConfirmation(this._confirmed);
        break;
      case 'information':
        // Information type is always valid
        this._validationError = null;
        break;
    }
  }

  // ---------------------------------------------------------------------------
  // Submission State
  // ---------------------------------------------------------------------------

  /**
   * Gets the current submission state.
   */
  get submissionState(): FeedbackSubmissionState {
    return this._submissionState;
  }

  /**
   * Gets the submission error message, if any.
   */
  get submissionError(): string | null {
    return this._submissionError;
  }

  /**
   * Gets whether submission is in progress.
   */
  get isSubmitting(): boolean {
    return this._submissionState === 'submitting';
  }

  /**
   * Gets whether submission has completed successfully.
   */
  get isSubmitted(): boolean {
    return this._submissionState === 'submitted';
  }

  /**
   * Gets whether submission failed.
   */
  get hasSubmissionError(): boolean {
    return this._submissionState === 'error';
  }

  /**
   * Gets whether the panel is idle (ready for input).
   */
  get isIdle(): boolean {
    return this._submissionState === 'idle';
  }

  /**
   * Gets whether submission is allowed in the current state.
   */
  get canSubmit(): boolean {
    return canSubmitFeedback(
      this._feedbackType,
      this._textResponse,
      this._selectedOptionIds,
      this._confirmed,
      this._submissionState,
      this._validationError,
    );
  }

  /**
   * Submits the feedback response.
   *
   * Validates the input and transitions to 'submitting' state.
   * Triggers the onSubmit callback if configured.
   *
   * @returns True if submission was initiated, false if validation failed
   */
  submit(): boolean {
    if (!this.canSubmit) {
      return false;
    }

    if (this._feedbackId === null) {
      return false;
    }

    this._submissionState = 'submitting';
    this._submissionError = null;

    if (this.config.onSubmit) {
      this.config.onSubmit(this.getResponse());
    }

    return true;
  }

  /**
   * Marks the submission as successful.
   *
   * Typically called when the server acknowledges the submission.
   */
  confirmSubmission(): void {
    if (this._submissionState !== 'submitting') {
      return;
    }

    this._submissionState = 'submitted';
    this._submissionError = null;
  }

  /**
   * Marks the submission as failed.
   *
   * @param error - Error message describing the failure
   */
  failSubmission(error?: string): void {
    if (this._submissionState !== 'submitting') {
      return;
    }

    this._submissionState = 'error';
    this._submissionError = error ?? 'Failed to submit feedback';
  }

  /**
   * Resets the submission state to idle.
   *
   * Can be used after an error to allow retry.
   */
  resetSubmissionState(): void {
    this._submissionState = 'idle';
    this._submissionError = null;
  }

  /**
   * Retries a failed submission.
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
  // Rich Content
  // ---------------------------------------------------------------------------

  /**
   * Gets whether rich content can be viewed.
   */
  get canViewRichContent(): boolean {
    return this._hasRichContent && this._contentUrl !== null;
  }

  /**
   * Views the rich content.
   *
   * Triggers the onViewRichContent callback if configured.
   */
  viewRichContent(): void {
    if (!this.canViewRichContent || this._contentUrl === null) {
      return;
    }

    if (this.config.onViewRichContent) {
      this.config.onViewRichContent(this._contentUrl);
    }
  }

  // ---------------------------------------------------------------------------
  // Response Data
  // ---------------------------------------------------------------------------

  /**
   * Gets the current response data.
   */
  getResponse(): FeedbackResponse {
    return {
      feedbackId: this._feedbackId ?? '',
      feedbackType: this._feedbackType,
      selectedOptionIds: Array.from(this._selectedOptionIds),
      textResponse: this._textResponse.trim(),
      confirmed: this._confirmed,
      comment: this._comment.trim(),
      submittedAt: new Date(),
    };
  }

  // ---------------------------------------------------------------------------
  // Reset Methods
  // ---------------------------------------------------------------------------

  /**
   * Resets only the response state (not the feedback request data).
   */
  resetResponseState(): void {
    this._selectedOptionIds = new Set();
    this._textResponse = '';
    this._comment = '';
    this._confirmed = null;
    this._validationError = null;
    this._commentError = null;
  }

  /**
   * Resets all state to initial values.
   */
  reset(): void {
    this._isOpen = false;
    this._feedbackId = null;
    this._feedbackType = 'question';
    this._question = '';
    this._options = [];
    this._hasRichContent = false;
    this._contentUrl = null;
    this._expiresAt = null;
    this._allowMultipleSelection = true;
    this._taskId = null;
    this._taskName = null;
    this._selectedOptionIds = new Set();
    this._textResponse = '';
    this._comment = '';
    this._confirmed = null;
    this._validationError = null;
    this._commentError = null;
    this._submissionState = 'idle';
    this._submissionError = null;
    this._timeRemaining = -1;
    this._lastTimeUpdate = 0;
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];

    parts.push(this._isOpen ? 'open' : 'closed');

    if (this._feedbackId) {
      parts.push(`id: ${this._feedbackId}`);
    }

    parts.push(`type: ${this._feedbackType}`);
    parts.push(`state: ${this._submissionState}`);

    if (this._timeRemaining >= 0) {
      parts.push(`expires: ${this.formattedTimeRemaining}`);
    }

    if (this._validationError) {
      parts.push(`error: ${this._validationError}`);
    }

    return parts.join(' | ');
  }

  /**
   * Gets whether the panel has any user input.
   */
  get hasUserInput(): boolean {
    return (
      !this.isTextResponseEmpty ||
      this.hasSelectedOptions ||
      this.hasConfirmationAnswer ||
      !this.isCommentEmpty
    );
  }

  /**
   * Gets whether there are unsaved changes.
   */
  get hasUnsavedChanges(): boolean {
    return this.hasUserInput && this._submissionState === 'idle';
  }
}
