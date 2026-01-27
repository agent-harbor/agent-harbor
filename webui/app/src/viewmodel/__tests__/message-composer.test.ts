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

import { describe, it, expect } from 'vitest';
import {
  MessageComposerVM,
  type MessageComposerConfig,
  type Attachment,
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
 */
function createTestAttachment(
  name: string = 'test.png',
  type: Attachment['type'] = 'image',
): Attachment {
  return {
    id: `attachment-${Date.now()}-${Math.random()}`,
    name,
    type,
    size: 1024,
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
});
