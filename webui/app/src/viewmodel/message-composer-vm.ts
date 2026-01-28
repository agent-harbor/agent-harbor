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

  /**
   * Creates a new MessageComposerVM instance.
   *
   * @param config - Configuration with available files/commands and callbacks
   */
  constructor(config: MessageComposerConfig) {
    this.config = config;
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
   * Adds an attachment to the message.
   *
   * @param attachment - Attachment to add
   */
  addAttachment(attachment: Attachment): void {
    this._attachments = [...this._attachments, attachment];
  }

  /**
   * Removes an attachment by ID.
   *
   * @param attachmentId - ID of attachment to remove
   */
  removeAttachment(attachmentId: string): void {
    this._attachments = this._attachments.filter(a => a.id !== attachmentId);
  }

  /**
   * Clears all attachments.
   */
  clearAttachments(): void {
    this._attachments = [];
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
   * Does nothing if send is disabled.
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
   */
  get attachments(): Attachment[] {
    return this._attachments;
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
