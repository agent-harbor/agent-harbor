/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M15: Message Composer ViewModel Tests
 *
 * Comprehensive test suite for message composer functionality covering:
 * - Autocomplete trigger detection (@ for files, / for commands)
 * - Fuzzy matching for autocomplete results
 * - Attachment state management (add/remove)
 * - Send button state (enabled/disabled)
 * - Keyboard shortcuts (Enter/Shift+Enter/Ctrl+Enter)
 * - Draft autosave integration (reuses existing)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  MessageComposerVM,
  type MessageComposerConfig,
  type Attachment,
  type AttachmentType,
} from '../message-composer-vm';

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<MessageComposerConfig>): MessageComposerConfig {
  return {
    availableFiles: [
      'src/main.ts',
      'src/components/App.tsx',
      'src/utils/helpers.ts',
      'tests/main.test.ts',
      'README.md',
    ],
    availableCommands: ['/help', '/clear', '/reset', '/debug'],
    onSend: () => {},
    onDraftChange: () => {},
    ...overrides,
  };
}

/**
 * Helper to create a test attachment fixture
 *
 * @param name - File name (default: 'test.png')
 * @param type - Attachment type (default: 'image')
 * @param size - File size in bytes (default: 1024)
 * @param id - Optional specific ID (default: auto-generated)
 */
function createTestAttachment(
  name: string = 'test.png',
  type: Attachment['type'] = 'image',
  size: number = 1024,
  id?: string,
): Attachment {
  return {
    id: id ?? `attachment-${Date.now()}-${Math.random()}`,
    name,
    type,
    size,
  };
}

describe('M15: Message Composer ViewModel Tests', () => {
  describe('Autocomplete Trigger Detection', () => {
    it('test_composer_autocomplete_trigger: verifies @ character triggers file autocomplete', () => {
      // Arrange: Create composer with available files
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ character
      composer.updateContent('Hello @');

      // Assert: Autocomplete triggered with file suggestions
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('file');
      expect(composer.autocompleteState.suggestions.length).toBeGreaterThan(0);
    });

    it('test_composer_autocomplete_command_trigger: verifies / character triggers command autocomplete', () => {
      // Arrange: Create composer with available commands
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type / character at beginning of line
      composer.updateContent('/');

      // Assert: Autocomplete triggered with command suggestions
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('command');
      expect(composer.autocompleteState.suggestions).toContain('/help');
      expect(composer.autocompleteState.suggestions).toContain('/clear');
    });

    it('test_composer_autocomplete_mid_word_no_trigger: verifies @ mid-word does not trigger', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ in middle of word
      composer.updateContent('email@example.com');

      // Assert: Autocomplete NOT triggered (@ is mid-word)
      expect(composer.autocompleteState.isVisible).toBe(false);
    });

    it('test_composer_autocomplete_space_before_trigger: verifies @ after space triggers', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ after space
      composer.updateContent('Check the file @');

      // Assert: Autocomplete triggered
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('file');
    });

    it('test_composer_autocomplete_newline_before_trigger: verifies @ after newline triggers', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ at beginning of new line
      composer.updateContent('First line\n@');

      // Assert: Autocomplete triggered
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('file');
    });

    it('test_composer_autocomplete_no_trigger_without_special_char: verifies regular typing has no autocomplete', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type regular text
      composer.updateContent('Hello world');

      // Assert: No autocomplete
      expect(composer.autocompleteState.isVisible).toBe(false);
    });

    it('test_composer_autocomplete_command_only_at_start: verifies / only triggers at line start', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type / mid-sentence
      composer.updateContent('This is a test/example');

      // Assert: Autocomplete NOT triggered (/ must be at line start)
      expect(composer.autocompleteState.isVisible).toBe(false);
    });
  });

  describe('Fuzzy Matching for Autocomplete', () => {
    it('test_composer_autocomplete_fuzzy_match: verifies fuzzy matching filters file suggestions', () => {
      // Arrange: Create composer with available files
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ followed by partial filename
      composer.updateContent('@main');

      // Assert: Autocomplete shows matching files
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.suggestions).toContain('src/main.ts');
      expect(composer.autocompleteState.suggestions).toContain('tests/main.test.ts');
      expect(composer.autocompleteState.suggestions).not.toContain('README.md');
    });

    it('test_composer_autocomplete_fuzzy_match_case_insensitive: verifies case-insensitive matching', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type uppercase query
      composer.updateContent('@MAIN');

      // Assert: Matches files regardless of case
      expect(composer.autocompleteState.suggestions).toContain('src/main.ts');
      expect(composer.autocompleteState.suggestions).toContain('tests/main.test.ts');
    });

    it('test_composer_autocomplete_fuzzy_match_path_components: verifies matching across path components', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type query matching subdirectory
      composer.updateContent('@comp');

      // Assert: Matches 'components' in path
      expect(composer.autocompleteState.suggestions).toContain('src/components/App.tsx');
    });

    it('test_composer_autocomplete_fuzzy_match_no_results: verifies empty suggestions when no matches', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type query with no matches
      composer.updateContent('@nonexistent');

      // Assert: Autocomplete hidden (no suggestions)
      expect(composer.autocompleteState.isVisible).toBe(false);
      expect(composer.autocompleteState.suggestions).toHaveLength(0);
    });

    it('test_composer_autocomplete_fuzzy_match_command: verifies fuzzy matching for commands', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type / followed by partial command
      composer.updateContent('/he');

      // Assert: Matches /help
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.suggestions).toContain('/help');
      expect(composer.autocompleteState.suggestions).not.toContain('/clear');
    });

    it('test_composer_autocomplete_fuzzy_match_exact_match_hides: verifies menu hides when exact match', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type exact filename
      composer.updateContent('@src/main.ts');

      // Assert: Autocomplete hidden (exact match, nothing more to suggest)
      expect(composer.autocompleteState.isVisible).toBe(false);
    });

    it('test_composer_autocomplete_caret_position_reevaluation: verifies caret movement re-evaluates completions', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ and move caret
      composer.updateContent('Check @main');
      // After updateContent, caret is at end, autocomplete shows for '@main'
      // Now move caret to position 7 to evaluate '@' with empty query
      // Positions: 'Check @' is positions 0-6, so position 7 is right after '@'
      composer.updateCaretPosition(7); // Position after @ ('Check @')

      // Assert: Autocomplete shows file suggestions for @
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('file');

      // Act: Update content with command on new line and move caret to / position
      composer.updateContent('Check @main\n/help');
      // Positions: 'Check @main\n' = 12 chars, '/' = 1 char, so position 13 is right after '/'
      composer.updateCaretPosition(13); // Position after / on new line

      // Assert: Autocomplete shows command suggestions
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('command');
    });
  });

  describe('Attachment State Management', () => {
    it('test_composer_attachment_state: verifies add/remove attachments updates state', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add attachment
      const attachment1 = createTestAttachment('screenshot.png', 'image');
      composer.addAttachment(attachment1);

      // Assert: Attachment added
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachments[0]).toEqual(attachment1);
      expect(composer.isSendEnabled).toBe(true); // Send enabled with attachment

      // Act: Add another attachment
      const attachment2 = createTestAttachment('code.txt', 'file');
      composer.addAttachment(attachment2);

      // Assert: Both attachments present
      expect(composer.attachments).toHaveLength(2);

      // Act: Remove first attachment
      composer.removeAttachment(attachment1.id);

      // Assert: Only second attachment remains
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachments[0]).toEqual(attachment2);

      // Act: Remove second attachment
      composer.removeAttachment(attachment2.id);

      // Assert: No attachments
      expect(composer.attachments).toHaveLength(0);
      expect(composer.isSendEnabled).toBe(false); // Send disabled without content or attachments
    });

    it('test_composer_attachment_add_multiple: verifies multiple attachments can be added', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add multiple attachments
      composer.addAttachment(createTestAttachment('file1.png', 'image'));
      composer.addAttachment(createTestAttachment('file2.jpg', 'image'));
      composer.addAttachment(createTestAttachment('doc.pdf', 'file'));

      // Assert: All attachments present
      expect(composer.attachments).toHaveLength(3);
    });

    it('test_composer_attachment_remove_nonexistent: verifies removing nonexistent attachment is safe', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.addAttachment(createTestAttachment());

      // Act: Try to remove non-existent attachment
      composer.removeAttachment('nonexistent-id');

      // Assert: Original attachment still present
      expect(composer.attachments).toHaveLength(1);
    });

    it('test_composer_attachment_clear_all: verifies clearing all attachments', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.addAttachment(createTestAttachment('file1.png'));
      composer.addAttachment(createTestAttachment('file2.jpg'));

      // Act: Clear all attachments
      composer.clearAttachments();

      // Assert: All attachments removed
      expect(composer.attachments).toHaveLength(0);
    });

    it('test_composer_attachment_types: verifies different attachment types are tracked', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add different types
      const imageAttachment = createTestAttachment('photo.jpg', 'image');
      const fileAttachment = createTestAttachment('document.pdf', 'file');
      composer.addAttachment(imageAttachment);
      composer.addAttachment(fileAttachment);

      // Assert: Both types present
      const hasImage = composer.attachments.some(a => a.type === 'image');
      const hasFile = composer.attachments.some(a => a.type === 'file');
      expect(hasImage).toBe(true);
      expect(hasFile).toBe(true);
    });
  });

  describe('Send Button State', () => {
    it('test_composer_send_button_state: verifies send button disabled when content invalid', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Assert: Initially disabled (no content, no attachments)
      expect(composer.isSendEnabled).toBe(false);

      // Act: Add content
      composer.updateContent('Hello world');

      // Assert: Enabled with content
      expect(composer.isSendEnabled).toBe(true);

      // Act: Clear content
      composer.updateContent('');

      // Assert: Disabled again
      expect(composer.isSendEnabled).toBe(false);

      // Act: Add attachment
      composer.addAttachment(createTestAttachment());

      // Assert: Enabled with attachment (even without content)
      expect(composer.isSendEnabled).toBe(true);

      // Act: Remove attachment
      composer.clearAttachments();

      // Assert: Disabled again
      expect(composer.isSendEnabled).toBe(false);
    });

    it('test_composer_send_button_whitespace_only: verifies whitespace-only content does not enable send', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type only whitespace
      composer.updateContent('   \n\t  ');

      // Assert: Send button disabled
      expect(composer.isSendEnabled).toBe(false);
    });

    it('test_composer_send_button_content_and_attachment: verifies enabled with both content and attachment', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add both content and attachment
      composer.updateContent('Check this out');
      composer.addAttachment(createTestAttachment());

      // Assert: Send enabled
      expect(composer.isSendEnabled).toBe(true);

      // Assert: Content and attachment both present
      expect(composer.content).toBe('Check this out');
      expect(composer.attachments).toHaveLength(1);
    });
  });

  describe('Keyboard Shortcuts', () => {
    it('test_composer_keyboard_shortcuts: verifies Enter (send) vs Shift+Enter (newline) behavior', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(
        createTestConfig({
          onSend,
        }),
      );
      composer.updateContent('Hello world');

      // Act: Press Enter (should send)
      const enterResult = composer.handleKeyPress({
        key: 'Enter',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Message sent
      expect(enterResult.shouldSend).toBe(true);
      expect(enterResult.shouldInsertNewline).toBe(false);
      expect(onSend).toHaveBeenCalledWith('Hello world', []);

      // Act: Press Shift+Enter (should insert newline)
      const shiftEnterResult = composer.handleKeyPress({
        key: 'Enter',
        shiftKey: true,
        ctrlKey: false,
      });

      // Assert: Newline inserted, NOT sent
      expect(shiftEnterResult.shouldSend).toBe(false);
      expect(shiftEnterResult.shouldInsertNewline).toBe(true);
      expect(onSend).toHaveBeenCalledTimes(1); // Still only called once
    });

    it('test_composer_keyboard_ctrl_enter_send: verifies Ctrl+Enter sends message', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      composer.updateContent('Test message');

      // Act: Press Ctrl+Enter
      const result = composer.handleKeyPress({
        key: 'Enter',
        shiftKey: false,
        ctrlKey: true,
      });

      // Assert: Message sent
      expect(result.shouldSend).toBe(true);
      expect(onSend).toHaveBeenCalledWith('Test message', []);
    });

    it('test_composer_keyboard_enter_disabled_no_send: verifies Enter does not send when disabled', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      // No content, no attachments - send disabled

      // Act: Press Enter
      const result = composer.handleKeyPress({
        key: 'Enter',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: NOT sent
      expect(result.shouldSend).toBe(false);
      expect(onSend).not.toHaveBeenCalled();
    });

    it('test_composer_keyboard_escape_hides_autocomplete: verifies Escape hides autocomplete', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@main'); // Trigger autocomplete

      // Assert: Autocomplete visible
      expect(composer.autocompleteState.isVisible).toBe(true);

      // Act: Press Escape
      composer.handleKeyPress({
        key: 'Escape',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Autocomplete hidden
      expect(composer.autocompleteState.isVisible).toBe(false);
    });

    it('test_composer_keyboard_arrow_keys_navigate_autocomplete: verifies arrow keys navigate suggestions', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@'); // Trigger autocomplete with all files

      // Assert: Autocomplete visible, no selection
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.selectedIndex).toBe(0);

      // Act: Press ArrowDown
      composer.handleKeyPress({
        key: 'ArrowDown',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Selection moved down
      expect(composer.autocompleteState.selectedIndex).toBe(1);

      // Act: Press ArrowDown again
      composer.handleKeyPress({
        key: 'ArrowDown',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Selection moved down again
      expect(composer.autocompleteState.selectedIndex).toBe(2);

      // Act: Press ArrowUp
      composer.handleKeyPress({
        key: 'ArrowUp',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Selection moved back up
      expect(composer.autocompleteState.selectedIndex).toBe(1);
    });

    it('test_composer_keyboard_tab_accepts_autocomplete: verifies Tab accepts selected suggestion', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@main'); // Trigger autocomplete

      // Act: Press Tab to accept suggestion
      const result = composer.handleKeyPress({
        key: 'Tab',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Suggestion accepted and inserted
      expect(result.shouldAcceptSuggestion).toBe(true);
      expect(composer.autocompleteState.isVisible).toBe(false);
      // Content should have suggestion inserted (handled by component)
    });

    it('test_composer_keyboard_enter_accepts_autocomplete: verifies Enter accepts suggestion when autocomplete visible', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      composer.updateContent('@main'); // Trigger autocomplete

      // Act: Press Enter
      const result = composer.handleKeyPress({
        key: 'Enter',
        shiftKey: false,
        ctrlKey: false,
      });

      // Assert: Suggestion accepted, NOT sent
      expect(result.shouldAcceptSuggestion).toBe(true);
      expect(result.shouldSend).toBe(false);
      expect(onSend).not.toHaveBeenCalled();
    });
  });

  describe('Draft Autosave Integration', () => {
    it('test_composer_draft_autosave_callback: verifies onDraftChange called on content updates', () => {
      // Arrange
      const onDraftChange = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onDraftChange }));

      // Act: Update content
      composer.updateContent('Draft content');

      // Assert: Callback invoked
      expect(onDraftChange).toHaveBeenCalledWith('Draft content');

      // Act: Update again
      composer.updateContent('Updated draft');

      // Assert: Callback invoked again
      expect(onDraftChange).toHaveBeenCalledWith('Updated draft');
      expect(onDraftChange).toHaveBeenCalledTimes(2);
    });

    it('test_composer_draft_autosave_not_called_on_send: verifies onDraftChange not called after send', () => {
      // Arrange
      const onDraftChange = vi.fn();
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onDraftChange, onSend }));
      composer.updateContent('Message to send');

      // Act: Send message
      composer.send();

      // Assert: onSend called, content cleared, onDraftChange called with empty string
      expect(onSend).toHaveBeenCalledWith('Message to send', []);
      expect(composer.content).toBe('');
      expect(onDraftChange).toHaveBeenCalledWith(''); // Called on clear after send
    });

    it('test_composer_restore_draft: verifies draft content can be restored', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Update content (simulate draft save)
      composer.updateContent('Draft in progress');

      // Assert: Content preserved
      expect(composer.content).toBe('Draft in progress');

      // Simulate page reload - create new composer and restore
      const restoredComposer = new MessageComposerVM(createTestConfig());
      restoredComposer.updateContent('Draft in progress'); // Restore from storage

      // Assert: Draft restored
      expect(restoredComposer.content).toBe('Draft in progress');
    });
  });

  describe('Send Action', () => {
    it('test_composer_send_clears_content: verifies send clears content and attachments', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      composer.updateContent('Test message');
      composer.addAttachment(createTestAttachment());

      // Act: Send message
      composer.send();

      // Assert: Content and attachments cleared
      expect(composer.content).toBe('');
      expect(composer.attachments).toHaveLength(0);
      expect(composer.isSendEnabled).toBe(false);
    });

    it('test_composer_send_with_attachments: verifies send includes attachments', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      const attachment = createTestAttachment();
      composer.updateContent('Check this file');
      composer.addAttachment(attachment);

      // Act: Send message
      composer.send();

      // Assert: onSend called with content and attachments
      expect(onSend).toHaveBeenCalledWith('Check this file', [attachment]);
    });

    it('test_composer_send_attachment_only: verifies send works with attachment only (no text)', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      const attachment = createTestAttachment();
      composer.addAttachment(attachment);

      // Act: Send message
      composer.send();

      // Assert: onSend called with empty content and attachment
      expect(onSend).toHaveBeenCalledWith('', [attachment]);
    });

    it('test_composer_send_disabled_does_nothing: verifies send does nothing when disabled', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      // No content, no attachments

      // Act: Try to send
      composer.send();

      // Assert: onSend NOT called
      expect(onSend).not.toHaveBeenCalled();
    });
  });

  describe('Edge Cases', () => {
    it('test_composer_autocomplete_with_multiple_triggers_same_line: verifies last trigger on line is used', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type multiple @ on same line
      // 'Check @file1 and @' is positions 0-17, so position 18 is right after second @
      composer.updateContent('Check @file1 and @file2');
      composer.updateCaretPosition(18); // Position after second @ ('Check @file1 and @')

      // Assert: Autocomplete triggered for second @
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.type).toBe('file');
    });

    it('test_composer_autocomplete_backspace_to_trigger: verifies backspacing to trigger re-shows autocomplete', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type @ and some text
      composer.updateContent('@main');
      expect(composer.autocompleteState.isVisible).toBe(true);

      // Act: Backspace to just @
      composer.updateContent('@');

      // Assert: Autocomplete still visible with all files
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.suggestions).toContain('src/main.ts');
      expect(composer.autocompleteState.suggestions).toContain('README.md');
    });

    it('test_composer_autocomplete_multiline_content: verifies autocomplete works with multiline content', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type multiline content with @ on second line
      // 'First line\n' = 11 chars (positions 0-10)
      // 'Second line @' = 13 chars (positions 11-23)
      // Position 24 is right after '@' on second line
      composer.updateContent('First line\nSecond line @main');
      composer.updateCaretPosition(24); // Position after @ on second line

      // Assert: Autocomplete triggered
      expect(composer.autocompleteState.isVisible).toBe(true);
      expect(composer.autocompleteState.suggestions).toContain('src/main.ts');
    });

    it('test_composer_content_trim: verifies content is not auto-trimmed (preserves user formatting)', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Type content with leading/trailing whitespace
      composer.updateContent('  Hello world  ');

      // Assert: Whitespace preserved
      expect(composer.content).toBe('  Hello world  ');
    });

    it('test_composer_empty_suggestions_list: verifies autocomplete handles empty suggestions gracefully', () => {
      // Arrange
      const composer = new MessageComposerVM(
        createTestConfig({
          availableFiles: [], // No files available
        }),
      );

      // Act: Try to trigger autocomplete
      composer.updateContent('@');

      // Assert: Autocomplete not visible (no suggestions)
      expect(composer.autocompleteState.isVisible).toBe(false);
      expect(composer.autocompleteState.suggestions).toHaveLength(0);
    });
  });

  describe('Autocomplete Selection and Acceptance', () => {
    it('test_composer_autocomplete_select_suggestion: verifies selecting a suggestion', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@main');

      // Act: Select suggestion by index
      composer.selectAutocompleteSuggestion(0);

      // Assert: Suggestion selected
      expect(composer.autocompleteState.selectedIndex).toBe(0);
    });

    it('test_composer_autocomplete_accept_suggestion: verifies accepting selected suggestion', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@main');
      const selectedFile = composer.autocompleteState.suggestions[0];

      // Act: Accept suggestion
      composer.acceptAutocompleteSuggestion();

      // Assert: Content updated with suggestion, autocomplete hidden
      expect(composer.content).toContain(selectedFile);
      expect(composer.autocompleteState.isVisible).toBe(false);
    });

    it('test_composer_autocomplete_wrap_around_bottom: verifies arrow down wraps at bottom', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@');
      const lastIndex = composer.autocompleteState.suggestions.length - 1;

      // Act: Navigate to last item
      for (let i = 0; i < lastIndex; i++) {
        composer.handleKeyPress({ key: 'ArrowDown', shiftKey: false, ctrlKey: false });
      }

      // Assert: At last item
      expect(composer.autocompleteState.selectedIndex).toBe(lastIndex);

      // Act: Press arrow down again
      composer.handleKeyPress({ key: 'ArrowDown', shiftKey: false, ctrlKey: false });

      // Assert: Wrapped to first item
      expect(composer.autocompleteState.selectedIndex).toBe(0);
    });

    it('test_composer_autocomplete_wrap_around_top: verifies arrow up wraps at top', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.updateContent('@');

      // Assert: At first item
      expect(composer.autocompleteState.selectedIndex).toBe(0);

      // Act: Press arrow up
      composer.handleKeyPress({ key: 'ArrowUp', shiftKey: false, ctrlKey: false });

      // Assert: Wrapped to last item
      const lastIndex = composer.autocompleteState.suggestions.length - 1;
      expect(composer.autocompleteState.selectedIndex).toBe(lastIndex);
    });
  });

  describe('Attachment Validation and Management', () => {
    it('test_composer_attachment_size_limit: verifies attachment within size limit is accepted', () => {
      // Arrange: Create composer with 1MB max attachment size
      const maxSize = 1 * 1024 * 1024; // 1MB
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: maxSize,
        }),
      );

      // Act: Add attachment within limit (500KB)
      const attachment = createTestAttachment('small.png', 'image', 500 * 1024);
      const result = composer.addAttachment(attachment);

      // Assert: Attachment added successfully
      expect(result.success).toBe(true);
      expect(result.error).toBeUndefined();
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachmentValidationState).toBe('valid');
    });

    it('test_composer_attachment_size_exceeded: verifies attachment exceeding size limit is rejected', () => {
      // Arrange: Create composer with 1MB max attachment size
      const maxSize = 1 * 1024 * 1024; // 1MB
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: maxSize,
        }),
      );

      // Act: Try to add attachment exceeding limit (2MB)
      const attachment = createTestAttachment('large.png', 'image', 2 * 1024 * 1024);
      const result = composer.addAttachment(attachment);

      // Assert: Attachment rejected with error
      expect(result.success).toBe(false);
      expect(result.error).toContain('exceeds maximum size');
      expect(composer.attachments).toHaveLength(0);
      expect(composer.attachmentValidationState).toBe('size_exceeded');
      expect(composer.attachmentValidationError).toContain('exceeds maximum size');
    });

    it('test_composer_attachment_total_size_exceeded: verifies multiple attachments exceeding total limit', () => {
      // Arrange: Create composer with 5MB total limit
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: 10 * 1024 * 1024, // 10MB per file
          maxTotalAttachmentSizeBytes: 5 * 1024 * 1024, // 5MB total
        }),
      );

      // Act: Add first attachment (3MB) - should succeed
      const attachment1 = createTestAttachment('file1.png', 'image', 3 * 1024 * 1024);
      const result1 = composer.addAttachment(attachment1);

      // Assert: First attachment added
      expect(result1.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);

      // Act: Try to add second attachment (3MB) - should fail (would exceed 5MB total)
      const attachment2 = createTestAttachment('file2.png', 'image', 3 * 1024 * 1024);
      const result2 = composer.addAttachment(attachment2);

      // Assert: Second attachment rejected
      expect(result2.success).toBe(false);
      expect(result2.error).toContain('Total attachments would exceed');
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachmentValidationState).toBe('size_exceeded');
    });

    it('test_composer_attachment_count_limit: verifies adding more attachments than allowed fails', () => {
      // Arrange: Create composer with max 2 attachments
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentCount: 2,
        }),
      );

      // Act: Add two attachments (should succeed)
      const result1 = composer.addAttachment(
        createTestAttachment('file1.png', 'image', 1024, 'id1'),
      );
      const result2 = composer.addAttachment(
        createTestAttachment('file2.png', 'image', 1024, 'id2'),
      );

      // Assert: Both added successfully
      expect(result1.success).toBe(true);
      expect(result2.success).toBe(true);
      expect(composer.attachments).toHaveLength(2);

      // Act: Try to add third attachment (should fail)
      const result3 = composer.addAttachment(
        createTestAttachment('file3.png', 'image', 1024, 'id3'),
      );

      // Assert: Third attachment rejected
      expect(result3.success).toBe(false);
      expect(result3.error).toContain('Maximum of 2 attachments allowed');
      expect(composer.attachments).toHaveLength(2);
      expect(composer.attachmentValidationState).toBe('count_exceeded');
    });

    it('test_composer_attachment_invalid_type: verifies unsupported file type is rejected when types restricted', () => {
      // Arrange: Create composer allowing only images
      const composer = new MessageComposerVM(
        createTestConfig({
          allowedAttachmentTypes: ['image'] as AttachmentType[],
        }),
      );

      // Act: Try to add a file (not image)
      const attachment = createTestAttachment('document.pdf', 'file', 1024);
      const result = composer.addAttachment(attachment);

      // Assert: Attachment rejected due to type
      expect(result.success).toBe(false);
      expect(result.error).toContain('is not allowed');
      expect(result.error).toContain('Allowed types: image');
      expect(composer.attachments).toHaveLength(0);
      expect(composer.attachmentValidationState).toBe('invalid_type');
    });

    it('test_composer_attachment_duplicate_detection: verifies duplicate file is rejected', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      const attachment = createTestAttachment('duplicate.png', 'image', 1024, 'same-id');

      // Act: Add attachment first time
      const result1 = composer.addAttachment(attachment);

      // Assert: First add succeeds
      expect(result1.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);

      // Act: Try to add same attachment again
      const result2 = composer.addAttachment(attachment);

      // Assert: Duplicate rejected
      expect(result2.success).toBe(false);
      expect(result2.error).toContain('already exists');
      expect(composer.attachments).toHaveLength(1);
    });

    it('test_composer_attachment_token_estimate_image: verifies ~750 tokens per image', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add image attachments
      composer.addAttachment(createTestAttachment('image1.png', 'image', 1024, 'img1'));
      composer.addAttachment(createTestAttachment('image2.jpg', 'image', 2048, 'img2'));

      // Assert: Token estimate is ~750 per image (size-independent for images)
      expect(composer.attachmentTokenEstimate).toBe(1500); // 750 * 2 images
    });

    it('test_composer_attachment_token_estimate_file: verifies ~100 tokens per KB for files', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add file attachments (10KB each)
      const tenKB = 10 * 1024;
      composer.addAttachment(createTestAttachment('doc1.txt', 'file', tenKB, 'file1'));
      composer.addAttachment(createTestAttachment('doc2.txt', 'file', tenKB, 'file2'));

      // Assert: Token estimate is ~100 per KB for files
      // 10KB * 100 tokens/KB = 1000 tokens per file, 2 files = 2000 tokens
      expect(composer.attachmentTokenEstimate).toBe(2000);
    });

    it('test_composer_attachment_token_estimate_mixed: verifies token estimate for mixed types', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add mixed attachments
      composer.addAttachment(createTestAttachment('image.png', 'image', 5 * 1024, 'img'));
      composer.addAttachment(createTestAttachment('doc.txt', 'file', 5 * 1024, 'doc'));

      // Assert: Image = 750, File (5KB) = 500 (5 * 100), Total = 1250
      expect(composer.attachmentTokenEstimate).toBe(1250);
    });

    it('test_composer_attachment_ordering: verifies attachments maintain insertion order', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add attachments in specific order
      composer.addAttachment(createTestAttachment('first.png', 'image', 1024, 'id-first'));
      composer.addAttachment(createTestAttachment('second.png', 'image', 1024, 'id-second'));
      composer.addAttachment(createTestAttachment('third.png', 'image', 1024, 'id-third'));

      // Assert: Order preserved
      expect(composer.attachments[0]?.name).toBe('first.png');
      expect(composer.attachments[1]?.name).toBe('second.png');
      expect(composer.attachments[2]?.name).toBe('third.png');
    });

    it('test_composer_attachment_reorder: verifies reorderAttachments method', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.addAttachment(createTestAttachment('A.png', 'image', 1024, 'id-a'));
      composer.addAttachment(createTestAttachment('B.png', 'image', 1024, 'id-b'));
      composer.addAttachment(createTestAttachment('C.png', 'image', 1024, 'id-c'));

      // Assert initial order
      expect(composer.attachments.map(a => a.name)).toEqual(['A.png', 'B.png', 'C.png']);

      // Act: Move first item to last position
      composer.reorderAttachments(0, 2);

      // Assert: Order changed (A moved to position 2)
      expect(composer.attachments.map(a => a.name)).toEqual(['B.png', 'C.png', 'A.png']);

      // Act: Move last item to first position
      composer.reorderAttachments(2, 0);

      // Assert: A is back at first
      expect(composer.attachments.map(a => a.name)).toEqual(['A.png', 'B.png', 'C.png']);
    });

    it('test_composer_attachment_reorder_invalid_indices: verifies reorder with invalid indices is no-op', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      composer.addAttachment(createTestAttachment('A.png', 'image', 1024, 'id-a'));
      composer.addAttachment(createTestAttachment('B.png', 'image', 1024, 'id-b'));

      const originalOrder = composer.attachments.map(a => a.name);

      // Act: Try invalid reorders
      composer.reorderAttachments(-1, 0); // Invalid from
      composer.reorderAttachments(0, -1); // Invalid to
      composer.reorderAttachments(5, 0); // Out of bounds from
      composer.reorderAttachments(0, 5); // Out of bounds to
      composer.reorderAttachments(0, 0); // Same position

      // Assert: Order unchanged
      expect(composer.attachments.map(a => a.name)).toEqual(originalOrder);
    });

    it('test_composer_attachment_get_by_id: verifies getAttachmentById method', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      const attachment1 = createTestAttachment('file1.png', 'image', 1024, 'unique-id-1');
      const attachment2 = createTestAttachment('file2.png', 'image', 2048, 'unique-id-2');
      composer.addAttachment(attachment1);
      composer.addAttachment(attachment2);

      // Act & Assert: Find existing attachment
      const found1 = composer.getAttachmentById('unique-id-1');
      expect(found1).toBeDefined();
      expect(found1?.name).toBe('file1.png');

      const found2 = composer.getAttachmentById('unique-id-2');
      expect(found2).toBeDefined();
      expect(found2?.name).toBe('file2.png');

      // Act & Assert: Non-existent ID returns undefined
      const notFound = composer.getAttachmentById('non-existent-id');
      expect(notFound).toBeUndefined();
    });

    it('test_composer_attachment_validation_state: verifies validation state transitions', () => {
      // Arrange: Create composer with limits
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: 1 * 1024 * 1024, // 1MB
          maxAttachmentCount: 2,
        }),
      );

      // Assert: Initial state is idle
      expect(composer.attachmentValidationState).toBe('idle');
      expect(composer.attachmentValidationError).toBeNull();

      // Act: Add valid attachment
      composer.addAttachment(createTestAttachment('valid.png', 'image', 100 * 1024, 'id1'));

      // Assert: State transitions to valid
      expect(composer.attachmentValidationState).toBe('valid');
      expect(composer.attachmentValidationError).toBeNull();

      // Act: Try to add oversized attachment
      composer.addAttachment(createTestAttachment('large.png', 'image', 2 * 1024 * 1024, 'id2'));

      // Assert: State transitions to size_exceeded
      expect(composer.attachmentValidationState).toBe('size_exceeded');
      expect(composer.attachmentValidationError).not.toBeNull();

      // Act: Clear attachments
      composer.clearAttachments();

      // Assert: State resets to idle
      expect(composer.attachmentValidationState).toBe('idle');
      expect(composer.attachmentValidationError).toBeNull();
    });

    it('test_composer_attachment_total_size: verifies totalAttachmentSize computed property', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Assert: Initial size is 0
      expect(composer.totalAttachmentSize).toBe(0);

      // Act: Add attachments with known sizes
      composer.addAttachment(createTestAttachment('file1.png', 'image', 1000, 'id1'));
      composer.addAttachment(createTestAttachment('file2.png', 'image', 2000, 'id2'));
      composer.addAttachment(createTestAttachment('file3.txt', 'file', 3000, 'id3'));

      // Assert: Total size is sum of all attachment sizes
      expect(composer.totalAttachmentSize).toBe(6000);

      // Act: Remove one attachment
      composer.removeAttachment('id2');

      // Assert: Total size updated
      expect(composer.totalAttachmentSize).toBe(4000);
    });

    it('test_composer_attachment_validation_after_remove: verifies state resets after removing attachment', () => {
      // Arrange
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentCount: 1,
        }),
      );

      // Act: Add one valid attachment
      composer.addAttachment(createTestAttachment('file1.png', 'image', 1024, 'id1'));
      expect(composer.attachmentValidationState).toBe('valid');

      // Act: Try to exceed count limit
      composer.addAttachment(createTestAttachment('file2.png', 'image', 1024, 'id2'));
      expect(composer.attachmentValidationState).toBe('count_exceeded');

      // Act: Remove attachment
      composer.removeAttachment('id1');

      // Assert: State transitions appropriately
      expect(composer.attachmentValidationState).toBe('idle'); // No attachments left
      expect(composer.attachmentValidationError).toBeNull();
    });

    it('test_composer_attachment_validation_state_after_send: verifies state resets after send', () => {
      // Arrange
      const onSend = vi.fn();
      const composer = new MessageComposerVM(createTestConfig({ onSend }));
      composer.addAttachment(createTestAttachment('file.png', 'image', 1024, 'id'));
      expect(composer.attachmentValidationState).toBe('valid');

      // Act: Send message
      composer.send();

      // Assert: State resets to idle
      expect(composer.attachmentValidationState).toBe('idle');
      expect(composer.attachmentValidationError).toBeNull();
    });

    it('test_composer_default_limits: verifies default configuration values', () => {
      // Arrange & Act: Create composer with no custom limits
      const composer = new MessageComposerVM(createTestConfig());

      // Assert: Default values are applied
      expect(composer.maxAttachmentSizeBytes).toBe(10 * 1024 * 1024); // 10MB
      expect(composer.maxTotalAttachmentSizeBytes).toBe(50 * 1024 * 1024); // 50MB
      expect(composer.maxAttachmentCount).toBe(10);
      expect(composer.allowedAttachmentTypes).toEqual([]); // All types allowed
    });

    it('test_composer_validate_attachment_without_adding: verifies validateAttachment method', () => {
      // Arrange
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: 1 * 1024 * 1024,
        }),
      );

      // Act: Validate a valid attachment (without adding)
      const validAttachment = createTestAttachment('small.png', 'image', 500 * 1024);
      const validResult = composer.validateAttachment(validAttachment);

      // Assert: Validation passes, but not added
      expect(validResult.valid).toBe(true);
      expect(validResult.error).toBeUndefined();
      expect(composer.attachments).toHaveLength(0);

      // Act: Validate an invalid attachment (without adding)
      const invalidAttachment = createTestAttachment('large.png', 'image', 2 * 1024 * 1024);
      const invalidResult = composer.validateAttachment(invalidAttachment);

      // Assert: Validation fails, not added
      expect(invalidResult.valid).toBe(false);
      expect(invalidResult.error).toContain('exceeds maximum size');
      expect(composer.attachments).toHaveLength(0);
    });
  });

  describe('Attachment Edge Cases', () => {
    it('test_composer_attachment_zero_size: verifies zero-size file handling', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add zero-size attachment
      const attachment = createTestAttachment('empty.txt', 'file', 0);
      const result = composer.addAttachment(attachment);

      // Assert: Zero-size file is accepted (valid edge case)
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);
      expect(composer.totalAttachmentSize).toBe(0);
      // Token estimate for 0KB file should be 0
      expect(composer.attachmentTokenEstimate).toBe(0);
    });

    it('test_composer_attachment_exactly_at_limit: verifies file exactly at size limit is accepted', () => {
      // Arrange: Create composer with exact limit
      const exactLimit = 1024 * 1024; // 1MB exactly
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: exactLimit,
        }),
      );

      // Act: Add attachment exactly at limit
      const attachment = createTestAttachment('exact.png', 'image', exactLimit);
      const result = composer.addAttachment(attachment);

      // Assert: File at exact limit is accepted
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachmentValidationState).toBe('valid');
    });

    it('test_composer_attachment_one_byte_over_limit: verifies file one byte over limit is rejected', () => {
      // Arrange
      const limit = 1024 * 1024; // 1MB
      const composer = new MessageComposerVM(
        createTestConfig({
          maxAttachmentSizeBytes: limit,
        }),
      );

      // Act: Add attachment one byte over limit
      const attachment = createTestAttachment('over.png', 'image', limit + 1);
      const result = composer.addAttachment(attachment);

      // Assert: File one byte over is rejected
      expect(result.success).toBe(false);
      expect(result.error).toContain('exceeds maximum size');
      expect(composer.attachments).toHaveLength(0);
    });

    it('test_composer_attachment_empty_name: verifies attachment with empty name is accepted', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add attachment with empty name
      const attachment = createTestAttachment('', 'file', 1024);
      const result = composer.addAttachment(attachment);

      // Assert: Empty name is accepted (name validation is not enforced at this level)
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachments[0]?.name).toBe('');
    });

    it('test_composer_attachment_very_long_name: verifies attachment with very long name is accepted', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      const veryLongName = 'a'.repeat(1000) + '.png'; // 1000+ character filename

      // Act: Add attachment with very long name
      const attachment = createTestAttachment(veryLongName, 'image', 1024);
      const result = composer.addAttachment(attachment);

      // Assert: Long name is accepted (name length validation not enforced at this level)
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);
      expect(composer.attachments[0]?.name).toBe(veryLongName);
    });

    it('test_composer_attachment_special_characters: verifies special characters in filename are handled', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      const specialNames = [
        'file with spaces.png',
        'file-with-dashes.png',
        'file_with_underscores.png',
        'file.multiple.dots.png',
        'unicode_\u00e9\u00e8\u00ea.png', // accented characters
        'file (1).png', // parentheses
        "file'quote.png", // single quote
      ];

      // Act & Assert: Add each file with special characters
      specialNames.forEach((name, index) => {
        const attachment = createTestAttachment(name, 'image', 1024, `special-${index}`);
        const result = composer.addAttachment(attachment);
        expect(result.success).toBe(true);
      });

      expect(composer.attachments).toHaveLength(specialNames.length);
    });

    it('test_composer_attachment_total_size_exactly_at_limit: verifies total size exactly at limit', () => {
      // Arrange: 5MB total limit
      const totalLimit = 5 * 1024 * 1024;
      const composer = new MessageComposerVM(
        createTestConfig({
          maxTotalAttachmentSizeBytes: totalLimit,
        }),
      );

      // Act: Add attachments that sum exactly to limit
      composer.addAttachment(createTestAttachment('file1.png', 'image', 2 * 1024 * 1024, 'id1'));
      const result = composer.addAttachment(
        createTestAttachment('file2.png', 'image', 3 * 1024 * 1024, 'id2'),
      );

      // Assert: Both added (total = exactly 5MB)
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(2);
      expect(composer.totalAttachmentSize).toBe(totalLimit);
    });

    it('test_composer_attachment_remove_and_readd: verifies removing then re-adding same file works', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());
      const attachment = createTestAttachment('file.png', 'image', 1024, 'reusable-id');

      // Act: Add, remove, then add again
      composer.addAttachment(attachment);
      expect(composer.attachments).toHaveLength(1);

      composer.removeAttachment('reusable-id');
      expect(composer.attachments).toHaveLength(0);

      const result = composer.addAttachment(attachment);

      // Assert: Re-add succeeds
      expect(result.success).toBe(true);
      expect(composer.attachments).toHaveLength(1);
    });

    it('test_composer_attachment_allowed_types_empty_array: verifies empty allowedTypes allows all', () => {
      // Arrange: Explicitly set empty array (all types allowed)
      const composer = new MessageComposerVM(
        createTestConfig({
          allowedAttachmentTypes: [],
        }),
      );

      // Act: Add both image and file types
      const result1 = composer.addAttachment(
        createTestAttachment('image.png', 'image', 1024, 'id1'),
      );
      const result2 = composer.addAttachment(createTestAttachment('doc.txt', 'file', 1024, 'id2'));

      // Assert: Both types accepted
      expect(result1.success).toBe(true);
      expect(result2.success).toBe(true);
      expect(composer.attachments).toHaveLength(2);
    });

    it('test_composer_attachment_type_restriction_multiple_types: verifies multiple allowed types', () => {
      // Arrange: Allow both types explicitly
      const composer = new MessageComposerVM(
        createTestConfig({
          allowedAttachmentTypes: ['image', 'file'] as AttachmentType[],
        }),
      );

      // Act: Add both types
      const result1 = composer.addAttachment(
        createTestAttachment('image.png', 'image', 1024, 'id1'),
      );
      const result2 = composer.addAttachment(createTestAttachment('doc.txt', 'file', 1024, 'id2'));

      // Assert: Both accepted
      expect(result1.success).toBe(true);
      expect(result2.success).toBe(true);
    });

    it('test_composer_attachment_token_estimate_small_file: verifies token rounding for small files', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add very small file (100 bytes = 0.0977 KB)
      composer.addAttachment(createTestAttachment('tiny.txt', 'file', 100, 'tiny'));

      // Assert: Token estimate uses ceiling (100 bytes / 1024 * 100 = ~9.77, rounded up to 10)
      expect(composer.attachmentTokenEstimate).toBe(10);
    });

    it('test_composer_attachment_token_estimate_one_byte_file: verifies minimum token for tiny file', () => {
      // Arrange
      const composer = new MessageComposerVM(createTestConfig());

      // Act: Add 1-byte file
      composer.addAttachment(createTestAttachment('onebyte.txt', 'file', 1, 'one'));

      // Assert: Token estimate is at least 1 (Math.ceil ensures non-zero for non-empty files)
      expect(composer.attachmentTokenEstimate).toBe(1);
    });
  });
});
