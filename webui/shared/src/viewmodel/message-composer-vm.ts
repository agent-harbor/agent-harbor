/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M15: Message Composer ViewModel
 *
 * Pure presentation ViewModel for message composer functionality in chat interface.
 * Manages autocomplete triggers, fuzzy matching, attachments, send button state,
 * and keyboard shortcuts.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations.
 * All logic (autocomplete, attachments, send state) is synchronous state management.
 * Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const composer = new MessageComposerVM({
 *   availableFiles: ['src/main.ts', 'README.md'],
 *   availableCommands: ['/help', '/clear'],
 *   onSend: (content, attachments) => sendMessage(content, attachments),
 *   onDraftChange: (content) => saveDraft(content),
 * });
 *
 * composer.updateContent('@main'); // Triggers file autocomplete
 * composer.handleKeyPress({ key: 'Enter', shiftKey: false, ctrlKey: false }); // Send message
 * ```
 */

/**
 * Configuration for the message composer.
 */
export interface MessageComposerConfig {
  /** List of available files for @ autocomplete */
  availableFiles: string[];
  /** List of available commands for / autocomplete */
  availableCommands: string[];
  /** Callback when message is sent */
  onSend: (content: string, attachments: Attachment[]) => void;
  /** Callback when draft content changes (for autosave) */
  onDraftChange: (content: string) => void;
  /** Maximum size for a single attachment in bytes (default: 10MB) */
  maxAttachmentSizeBytes?: number;
  /** Maximum total size for all attachments in bytes (default: 50MB) */
  maxTotalAttachmentSizeBytes?: number;
  /** Maximum number of attachments allowed (default: 10) */
  maxAttachmentCount?: number;
  /** Allowed attachment types (default: all types) */
  allowedAttachmentTypes?: AttachmentType[];
}

/**
 * Attachment types supported by the composer.
 */
export type AttachmentType = 'image' | 'file';

/**
 * Attachment metadata.
 */
export interface Attachment {
  /** Unique identifier for the attachment */
  id: string;
  /** File name */
  name: string;
  /** Attachment type */
  type: AttachmentType;
  /** File size in bytes */
  size: number;
}

/**
 * Autocomplete state for file and command suggestions.
 */
export interface AutocompleteState {
  /** Whether autocomplete menu is visible */
  isVisible: boolean;
  /** Type of autocomplete (file or command) */
  type: 'file' | 'command' | null;
  /** Current autocomplete query (text after trigger) */
  query: string;
  /** Filtered suggestions based on query */
  suggestions: string[];
  /** Currently selected suggestion index */
  selectedIndex: number;
  /** Position of trigger character in content */
  triggerPosition: number;
}

/**
 * Result of keyboard event handling.
 */
export interface KeyPressResult {
  /** Whether message should be sent */
  shouldSend: boolean;
  /** Whether newline should be inserted */
  shouldInsertNewline: boolean;
  /** Whether autocomplete suggestion should be accepted */
  shouldAcceptSuggestion: boolean;
}

/**
 * Validation state for attachments.
 * Semantic state that can be used by UI to display appropriate feedback.
 */
export type AttachmentValidationState =
  | 'idle'
  | 'valid'
  | 'size_exceeded'
  | 'count_exceeded'
  | 'invalid_type';

/**
 * Result of attachment validation.
 */
export interface AttachmentValidationResult {
  /** Whether the attachment is valid */
  valid: boolean;
  /** Error message if validation failed */
  error?: string;
}

/**
 * Result of adding an attachment.
 */
export interface AddAttachmentResult {
  /** Whether the attachment was successfully added */
  success: boolean;
  /** Error message if adding failed */
  error?: string;
}

/**
 * ViewModel for Message Composer.
 *
 * Manages state for composing chat messages with:
 * - Autocomplete for files (@ trigger) and commands (/ trigger)
 * - Fuzzy matching for autocomplete results
 * - Attachment management (add/remove)
 * - Send button state (enabled/disabled)
 * - Keyboard shortcuts (Enter/Shift+Enter/Ctrl+Enter)
 * - Draft autosave integration
 */
/**
 * Default maximum attachment size: 10MB
 */
const DEFAULT_MAX_ATTACHMENT_SIZE_BYTES = 10 * 1024 * 1024;

/**
 * Default maximum total attachment size: 50MB
 */
const DEFAULT_MAX_TOTAL_ATTACHMENT_SIZE_BYTES = 50 * 1024 * 1024;

/**
 * Default maximum number of attachments
 */
const DEFAULT_MAX_ATTACHMENT_COUNT = 10;

/**
 * Token estimation constant: ~750 tokens per image
 * Based on typical Claude API image token costs.
 */
const TOKENS_PER_IMAGE = 750;

/**
 * Token estimation constant: ~100 tokens per KB for text files
 * This is a rough approximation for text-based file content.
 */
const TOKENS_PER_KB_FILE = 100;

export class MessageComposerVM {
  private config: MessageComposerConfig;
  private _content: string = '';
  private _attachments: Attachment[] = [];
  private _autocompleteState: AutocompleteState = {
    isVisible: false,
    type: null,
    query: '',
    suggestions: [],
    selectedIndex: 0,
    triggerPosition: -1,
  };
  private _caretPosition: number = 0;
  private _attachmentValidationState: AttachmentValidationState = 'idle';
  private _attachmentValidationError: string | null = null;

  /**
   * Maximum size for a single attachment in bytes.
   */
  readonly maxAttachmentSizeBytes: number;

  /**
   * Maximum total size for all attachments in bytes.
   */
  readonly maxTotalAttachmentSizeBytes: number;

  /**
   * Maximum number of attachments allowed.
   */
  readonly maxAttachmentCount: number;

  /**
   * Allowed attachment types. If empty array, all types are allowed.
   */
  readonly allowedAttachmentTypes: AttachmentType[];

  /**
   * Creates a new MessageComposerVM instance.
   *
   * @param config - Configuration with available files/commands and callbacks
   */
  constructor(config: MessageComposerConfig) {
    this.config = config;
    this.maxAttachmentSizeBytes =
      config.maxAttachmentSizeBytes ?? DEFAULT_MAX_ATTACHMENT_SIZE_BYTES;
    this.maxTotalAttachmentSizeBytes =
      config.maxTotalAttachmentSizeBytes ?? DEFAULT_MAX_TOTAL_ATTACHMENT_SIZE_BYTES;
    this.maxAttachmentCount = config.maxAttachmentCount ?? DEFAULT_MAX_ATTACHMENT_COUNT;
    // Empty array means all types are allowed
    this.allowedAttachmentTypes = config.allowedAttachmentTypes ?? [];
  }

  /**
   * Updates message content and evaluates autocomplete triggers.
   *
   * This method is called when user types in the text area.
   *
   * @param content - New message content
   */
  updateContent(content: string): void {
    this._content = content;
    this._caretPosition = content.length; // Default caret to end

    // Notify draft change for autosave
    this.config.onDraftChange(content);

    // Re-evaluate autocomplete
    this.evaluateAutocomplete();
  }

  /**
   * Updates caret position and re-evaluates autocomplete.
   *
   * Called when user moves caret with arrow keys or mouse.
   *
   * @param position - New caret position
   */
  updateCaretPosition(position: number): void {
    this._caretPosition = position;
    this.evaluateAutocomplete();
  }

  /**
   * Evaluates whether to show autocomplete based on current content and caret position.
   *
   * Autocomplete logic:
   * - @ triggers file autocomplete (must be preceded by whitespace/newline or be at start)
   * - / triggers command autocomplete (must be at beginning of line)
   * - Fuzzy matching filters suggestions based on query
   * - Menu hidden if no matches or only match equals typed token
   */
  private evaluateAutocomplete(): void {
    // Get current line up to caret
    const textBeforeCaret = this._content.substring(0, this._caretPosition);
    const currentLineStart = Math.max(textBeforeCaret.lastIndexOf('\n') + 1, 0);
    const currentLine = textBeforeCaret.substring(currentLineStart);

    // Check for @ trigger (file autocomplete)
    const atMatch = currentLine.match(/(^|\s)@([^\s]*)$/);
    if (
      atMatch &&
      atMatch[2] !== undefined &&
      atMatch.index !== undefined &&
      atMatch[1] !== undefined
    ) {
      const query = atMatch[2];
      const suggestions = this.fuzzyMatchFiles(query);

      // Hide if no suggestions
      if (suggestions.length === 0) {
        this._autocompleteState = {
          isVisible: false,
          type: null,
          query: '',
          suggestions: [],
          selectedIndex: 0,
          triggerPosition: -1,
        };
        return;
      }

      // Hide if only one match and it exactly equals the full path typed
      if (suggestions.length === 1 && query.length > 0 && suggestions[0] === query) {
        this._autocompleteState = {
          isVisible: false,
          type: null,
          query: '',
          suggestions: [],
          selectedIndex: 0,
          triggerPosition: -1,
        };
        return;
      }

      this._autocompleteState = {
        isVisible: true,
        type: 'file',
        query,
        suggestions,
        selectedIndex: 0,
        triggerPosition: currentLineStart + atMatch.index + atMatch[1].length,
      };
      return;
    }

    // Check for / trigger (command autocomplete, must be at line start)
    const slashMatch = currentLine.match(/^\/([^\s]*)$/);
    if (slashMatch && slashMatch[1] !== undefined) {
      const query = slashMatch[1];
      const suggestions = this.fuzzyMatchCommands(query);

      // Hide if no suggestions
      if (suggestions.length === 0) {
        this._autocompleteState = {
          isVisible: false,
          type: null,
          query: '',
          suggestions: [],
          selectedIndex: 0,
          triggerPosition: -1,
        };
        return;
      }

      // Hide if only one match and it exactly equals the command
      if (suggestions.length === 1 && query.length > 0 && suggestions[0] === `/${query}`) {
        this._autocompleteState = {
          isVisible: false,
          type: null,
          query: '',
          suggestions: [],
          selectedIndex: 0,
          triggerPosition: -1,
        };
        return;
      }

      this._autocompleteState = {
        isVisible: true,
        type: 'command',
        query,
        suggestions,
        selectedIndex: 0,
        triggerPosition: currentLineStart,
      };
      return;
    }

    // No trigger found - hide autocomplete
    this._autocompleteState = {
      isVisible: false,
      type: null,
      query: '',
      suggestions: [],
      selectedIndex: 0,
      triggerPosition: -1,
    };
  }

  /**
   * Performs fuzzy matching on available files.
   *
   * Case-insensitive substring matching across file paths.
   *
   * @param query - Search query
   * @returns Filtered list of matching files
   */
  private fuzzyMatchFiles(query: string): string[] {
    if (query === '') {
      return this.config.availableFiles;
    }

    const lowerQuery = query.toLowerCase();
    return this.config.availableFiles.filter(file => file.toLowerCase().includes(lowerQuery));
  }

  /**
   * Performs fuzzy matching on available commands.
   *
   * Case-insensitive substring matching.
   *
   * @param query - Search query (without leading /)
   * @returns Filtered list of matching commands
   */
  private fuzzyMatchCommands(query: string): string[] {
    if (query === '') {
      return this.config.availableCommands;
    }

    const lowerQuery = query.toLowerCase();
    return this.config.availableCommands.filter(cmd => cmd.toLowerCase().includes(lowerQuery));
  }

  /**
   * Validates an attachment before adding.
   *
   * Checks:
   * - Single file size limit
   * - Total size limit (if added)
   * - Attachment count limit (if added)
   * - File type restrictions (if configured)
   * - Duplicate detection (by ID)
   *
   * @param attachment - Attachment to validate
   * @returns Validation result with success status and optional error message
   */
  validateAttachment(attachment: Attachment): AttachmentValidationResult {
    // Check for duplicate by ID
    const isDuplicate = this._attachments.some(a => a.id === attachment.id);
    if (isDuplicate) {
      return {
        valid: false,
        error: `Attachment "${attachment.name}" already exists`,
      };
    }

    // Check single file size limit
    if (attachment.size > this.maxAttachmentSizeBytes) {
      const maxSizeMB = this.maxAttachmentSizeBytes / (1024 * 1024);
      return {
        valid: false,
        error: `Attachment "${attachment.name}" exceeds maximum size of ${maxSizeMB}MB`,
      };
    }

    // Check total size limit (current total + new attachment)
    const newTotalSize = this.totalAttachmentSize + attachment.size;
    if (newTotalSize > this.maxTotalAttachmentSizeBytes) {
      const maxTotalSizeMB = this.maxTotalAttachmentSizeBytes / (1024 * 1024);
      return {
        valid: false,
        error: `Total attachments would exceed maximum size of ${maxTotalSizeMB}MB`,
      };
    }

    // Check attachment count limit
    if (this._attachments.length >= this.maxAttachmentCount) {
      return {
        valid: false,
        error: `Maximum of ${this.maxAttachmentCount} attachments allowed`,
      };
    }

    // Check file type restrictions (if configured)
    if (
      this.allowedAttachmentTypes.length > 0 &&
      !this.allowedAttachmentTypes.includes(attachment.type)
    ) {
      const allowedTypesStr = this.allowedAttachmentTypes.join(', ');
      return {
        valid: false,
        error: `Attachment type "${attachment.type}" is not allowed. Allowed types: ${allowedTypesStr}`,
      };
    }

    return { valid: true };
  }

  /**
   * Adds an attachment to the message with validation.
   *
   * Validates the attachment before adding. Updates validation state
   * based on result.
   *
   * @param attachment - Attachment to add
   * @returns Result indicating success or failure with error message
   */
  addAttachment(attachment: Attachment): AddAttachmentResult {
    const validationResult = this.validateAttachment(attachment);

    if (!validationResult.valid) {
      // Set validation state based on error type
      this._attachmentValidationError = validationResult.error ?? null;

      if (validationResult.error?.includes('exceeds maximum size')) {
        this._attachmentValidationState = 'size_exceeded';
      } else if (validationResult.error?.includes('Total attachments would exceed')) {
        this._attachmentValidationState = 'size_exceeded';
      } else if (validationResult.error?.includes('Maximum of')) {
        this._attachmentValidationState = 'count_exceeded';
      } else if (validationResult.error?.includes('is not allowed')) {
        this._attachmentValidationState = 'invalid_type';
      } else {
        // For duplicates and other errors, keep as 'idle' or previous state
        // (duplicates are not really a validation error, more of a no-op)
      }

      return {
        success: false,
        error: validationResult.error ?? 'Validation failed',
      };
    }

    // Add attachment (maintains insertion order via array spread)
    this._attachments = [...this._attachments, attachment];

    // Update validation state to valid since we successfully added
    this._attachmentValidationState = 'valid';
    this._attachmentValidationError = null;

    return { success: true };
  }

  /**
   * Removes an attachment by ID.
   *
   * Resets validation state after removal.
   *
   * @param attachmentId - ID of attachment to remove
   */
  removeAttachment(attachmentId: string): void {
    this._attachments = this._attachments.filter(a => a.id !== attachmentId);

    // Reset validation state after removal
    if (this._attachments.length === 0) {
      this._attachmentValidationState = 'idle';
    } else {
      this._attachmentValidationState = 'valid';
    }
    this._attachmentValidationError = null;
  }

  /**
   * Clears all attachments.
   *
   * Resets validation state to idle.
   */
  clearAttachments(): void {
    this._attachments = [];
    this._attachmentValidationState = 'idle';
    this._attachmentValidationError = null;
  }

  /**
   * Gets an attachment by its ID.
   *
   * @param id - Attachment ID to find
   * @returns The attachment if found, undefined otherwise
   */
  getAttachmentById(id: string): Attachment | undefined {
    return this._attachments.find(a => a.id === id);
  }

  /**
   * Reorders attachments by moving an attachment from one index to another.
   *
   * If indices are out of bounds or equal, this is a no-op.
   *
   * @param fromIndex - Source index of attachment to move
   * @param toIndex - Destination index where attachment should be placed
   */
  reorderAttachments(fromIndex: number, toIndex: number): void {
    // Validate indices
    if (
      fromIndex < 0 ||
      fromIndex >= this._attachments.length ||
      toIndex < 0 ||
      toIndex >= this._attachments.length ||
      fromIndex === toIndex
    ) {
      return;
    }

    // Create new array with reordered attachments
    const newAttachments = [...this._attachments];
    const [movedAttachment] = newAttachments.splice(fromIndex, 1);

    // Type guard: movedAttachment should never be undefined given our bounds check
    if (movedAttachment === undefined) {
      return;
    }

    newAttachments.splice(toIndex, 0, movedAttachment);
    this._attachments = newAttachments;
  }

  /**
   * Handles keyboard events and returns action to take.
   *
   * Keyboard shortcuts:
   * - Enter: Send message (if send enabled) or accept autocomplete suggestion
   * - Shift+Enter: Insert newline
   * - Ctrl+Enter: Send message (if send enabled)
   * - Escape: Hide autocomplete
   * - Tab: Accept autocomplete suggestion
   * - ArrowDown: Move autocomplete selection down
   * - ArrowUp: Move autocomplete selection up
   *
   * @param event - Keyboard event details
   * @returns Result indicating what action to take
   */
  handleKeyPress(event: { key: string; shiftKey: boolean; ctrlKey: boolean }): KeyPressResult {
    const result: KeyPressResult = {
      shouldSend: false,
      shouldInsertNewline: false,
      shouldAcceptSuggestion: false,
    };

    // Handle autocomplete-specific keys
    if (this._autocompleteState.isVisible) {
      if (event.key === 'Escape') {
        this.hideAutocomplete();
        return result;
      }

      if (event.key === 'ArrowDown') {
        this.moveAutocompleteSelection(1);
        return result;
      }

      if (event.key === 'ArrowUp') {
        this.moveAutocompleteSelection(-1);
        return result;
      }

      if (event.key === 'Tab') {
        result.shouldAcceptSuggestion = true;
        this.acceptAutocompleteSuggestion();
        return result;
      }

      if (event.key === 'Enter' && !event.shiftKey && !event.ctrlKey) {
        result.shouldAcceptSuggestion = true;
        this.acceptAutocompleteSuggestion();
        return result;
      }
    }

    // Handle Enter key for sending
    if (event.key === 'Enter') {
      if (event.shiftKey) {
        // Shift+Enter: Insert newline
        result.shouldInsertNewline = true;
      } else if (event.ctrlKey || !event.shiftKey) {
        // Enter or Ctrl+Enter: Send if enabled
        if (this.isSendEnabled) {
          result.shouldSend = true;
          this.send();
        }
      }
    }

    return result;
  }

  /**
   * Hides autocomplete menu.
   */
  private hideAutocomplete(): void {
    this._autocompleteState = {
      isVisible: false,
      type: null,
      query: '',
      suggestions: [],
      selectedIndex: 0,
      triggerPosition: -1,
    };
  }

  /**
   * Moves autocomplete selection by delta (wraps around).
   *
   * @param delta - Direction to move (1 for down, -1 for up)
   */
  private moveAutocompleteSelection(delta: number): void {
    if (!this._autocompleteState.isVisible || this._autocompleteState.suggestions.length === 0) {
      return;
    }

    let newIndex = this._autocompleteState.selectedIndex + delta;

    // Wrap around
    if (newIndex >= this._autocompleteState.suggestions.length) {
      newIndex = 0;
    } else if (newIndex < 0) {
      newIndex = this._autocompleteState.suggestions.length - 1;
    }

    this._autocompleteState.selectedIndex = newIndex;
  }

  /**
   * Selects an autocomplete suggestion by index.
   *
   * @param index - Index of suggestion to select
   */
  selectAutocompleteSuggestion(index: number): void {
    if (index >= 0 && index < this._autocompleteState.suggestions.length) {
      this._autocompleteState.selectedIndex = index;
    }
  }

  /**
   * Accepts the currently selected autocomplete suggestion.
   *
   * Replaces the query text with the selected suggestion.
   */
  acceptAutocompleteSuggestion(): void {
    if (!this._autocompleteState.isVisible || this._autocompleteState.suggestions.length === 0) {
      return;
    }

    const selectedSuggestion =
      this._autocompleteState.suggestions[this._autocompleteState.selectedIndex];

    // Ensure selected suggestion exists (defensive check)
    if (selectedSuggestion === undefined) {
      return;
    }

    const triggerChar = this._autocompleteState.type === 'file' ? '@' : '/';

    // Find the trigger position
    const textBeforeTrigger = this._content.substring(0, this._autocompleteState.triggerPosition);
    const textAfterCaret = this._content.substring(this._caretPosition);

    // Reconstruct content with suggestion
    this._content = `${textBeforeTrigger}${triggerChar}${selectedSuggestion}${textAfterCaret}`;
    this._caretPosition = textBeforeTrigger.length + triggerChar.length + selectedSuggestion.length;

    // Hide autocomplete
    this.hideAutocomplete();

    // Notify draft change
    this.config.onDraftChange(this._content);
  }

  /**
   * Sends the message.
   *
   * Calls onSend callback and clears content and attachments.
   * Does nothing if send is disabled. Resets attachment validation state.
   */
  send(): void {
    if (!this.isSendEnabled) {
      return;
    }

    // Call onSend callback
    this.config.onSend(this._content, this._attachments);

    // Clear content and attachments
    this._content = '';
    this._attachments = [];
    this._caretPosition = 0;
    this.hideAutocomplete();

    // Reset attachment validation state
    this._attachmentValidationState = 'idle';
    this._attachmentValidationError = null;

    // Notify draft change (empty content after send)
    this.config.onDraftChange('');
  }

  /**
   * Gets current message content.
   */
  get content(): string {
    return this._content;
  }

  /**
   * Gets current attachments.
   * Attachments are returned in insertion order.
   */
  get attachments(): Attachment[] {
    return this._attachments;
  }

  /**
   * Gets total size of all attachments in bytes.
   */
  get totalAttachmentSize(): number {
    return this._attachments.reduce((sum, attachment) => sum + attachment.size, 0);
  }

  /**
   * Gets estimated token count for all attachments.
   *
   * Token estimation:
   * - Images: ~750 tokens per image (typical Claude API cost)
   * - Files: ~100 tokens per KB (approximation for text content)
   */
  get attachmentTokenEstimate(): number {
    return this._attachments.reduce((sum, attachment) => {
      if (attachment.type === 'image') {
        return sum + TOKENS_PER_IMAGE;
      } else {
        // File type: estimate based on size (~100 tokens per KB)
        const sizeInKB = attachment.size / 1024;
        return sum + Math.ceil(sizeInKB * TOKENS_PER_KB_FILE);
      }
    }, 0);
  }

  /**
   * Gets current attachment validation state.
   *
   * Semantic state for UI to determine appropriate feedback display:
   * - 'idle': No validation performed yet (no attachments)
   * - 'valid': All attachments pass validation
   * - 'size_exceeded': Last attachment exceeded size limit
   * - 'count_exceeded': Attachment count limit reached
   * - 'invalid_type': Last attachment had invalid type
   */
  get attachmentValidationState(): AttachmentValidationState {
    return this._attachmentValidationState;
  }

  /**
   * Gets current attachment validation error message, if any.
   */
  get attachmentValidationError(): string | null {
    return this._attachmentValidationError;
  }

  /**
   * Gets current autocomplete state.
   */
  get autocompleteState(): AutocompleteState {
    return this._autocompleteState;
  }

  /**
   * Determines whether send button should be enabled.
   *
   * Send enabled when:
   * - Content is non-empty (excluding whitespace-only) OR
   * - At least one attachment is present
   */
  get isSendEnabled(): boolean {
    const hasContent = this._content.trim().length > 0;
    const hasAttachments = this._attachments.length > 0;
    return hasContent || hasAttachments;
  }
}
