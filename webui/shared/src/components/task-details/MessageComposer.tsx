/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M15: Message Composer Component
 *
 * Pure presentation component for composing chat messages.
 * Uses MessageComposerVM for all business logic (autocomplete, attachments, send state).
 *
 * This component is a demonstration of how to integrate the MessageComposerVM.
 * It can be enhanced further with:
 * - Visual autocomplete dropdown rendering
 * - Attachment preview thumbnails
 * - Drag-and-drop file upload
 * - Rich text editing features
 */

import { createSignal, Show, For } from 'solid-js';
import { MessageComposerVM, type Attachment } from '../../viewmodel/message-composer-vm.js';

export interface MessageComposerProps {
  /** List of available files for @ autocomplete */
  availableFiles?: string[];
  /** List of available commands for / autocomplete */
  availableCommands?: string[];
  /** Callback when message is sent */
  onSend: (content: string, attachments: Attachment[]) => void;
  /** Callback when draft content changes (for autosave) */
  onDraftChange?: (content: string) => void;
  /** Initial draft content to restore */
  initialContent?: string;
}

/**
 * Message composer component with autocomplete, attachments, and keyboard shortcuts.
 *
 * Features:
 * - @ triggers file autocomplete
 * - / triggers command autocomplete (at line start)
 * - Fuzzy matching for suggestions
 * - Attachment management
 * - Enter to send, Shift+Enter for newline
 * - Send button enabled/disabled based on content
 * - Draft autosave integration
 */
export const MessageComposer = (props: MessageComposerProps) => {
  // Create ViewModel instance
  const vm = new MessageComposerVM({
    availableFiles: props.availableFiles || [],
    availableCommands: props.availableCommands || [],
    onSend: props.onSend,
    onDraftChange: props.onDraftChange || (() => {}),
  });

  // Restore initial content if provided
  if (props.initialContent) {
    vm.updateContent(props.initialContent);
  }

  // Reactive signals for UI state
  const [content, setContent] = createSignal(vm.content);
  const [isSendEnabled, setIsSendEnabled] = createSignal(vm.isSendEnabled);
  const [autocompleteState, setAutocompleteState] = createSignal(vm.autocompleteState);
  const [attachments, setAttachments] = createSignal(vm.attachments);

  // Textarea ref for focus management
  let textareaRef: HTMLTextAreaElement | undefined;

  // Handle textarea input
  const handleInput = (e: Event) => {
    const target = e.target as HTMLTextAreaElement;
    vm.updateContent(target.value);

    // Update reactive state
    setContent(vm.content);
    setIsSendEnabled(vm.isSendEnabled);
    setAutocompleteState({ ...vm.autocompleteState });
  };

  // Handle textarea key press
  const handleKeyPress = (e: KeyboardEvent) => {
    const result = vm.handleKeyPress({
      key: e.key,
      shiftKey: e.shiftKey,
      ctrlKey: e.ctrlKey || e.metaKey,
    });

    if (result.shouldSend) {
      e.preventDefault();
      // Content already sent by vm.handleKeyPress
      setContent('');
      setAttachments([]);
      setIsSendEnabled(false);
      setAutocompleteState({ ...vm.autocompleteState });
    } else if (result.shouldAcceptSuggestion) {
      e.preventDefault();
      // Suggestion already accepted by vm.handleKeyPress
      if (textareaRef) {
        textareaRef.value = vm.content;
      }
      setContent(vm.content);
      setAutocompleteState({ ...vm.autocompleteState });
    } else if (!result.shouldInsertNewline && e.key === 'Enter' && !e.shiftKey && !e.ctrlKey) {
      // Prevent Enter from inserting newline if autocomplete handled it
      if (autocompleteState().isVisible) {
        e.preventDefault();
      }
    }
  };

  // Handle send button click
  const handleSendClick = () => {
    vm.send();
    setContent('');
    setAttachments([]);
    setIsSendEnabled(false);
    setAutocompleteState({ ...vm.autocompleteState });
  };

  // Handle attachment add (simulated - would be file picker in real implementation)
  const handleAddAttachment = () => {
    const attachment: Attachment = {
      id: `attachment-${Date.now()}`,
      name: 'example-file.png',
      type: 'image',
      size: 1024,
    };
    vm.addAttachment(attachment);
    setAttachments([...vm.attachments]);
    setIsSendEnabled(vm.isSendEnabled);
  };

  // Handle attachment remove
  const handleRemoveAttachment = (attachmentId: string) => {
    vm.removeAttachment(attachmentId);
    setAttachments([...vm.attachments]);
    setIsSendEnabled(vm.isSendEnabled);
  };

  return (
    <div class="flex h-full flex-col">
      <div class="flex flex-1 flex-col">
        <div class="relative flex-1">
          {/* Control buttons */}
          <div class="mb-1 flex items-center justify-between px-1">
            <div class="flex items-center space-x-1">
              <button
                class="rounded p-1 text-sm text-muted hover:bg-surface-hover hover:text-primary"
                title="Add file context"
                type="button"
              >
                📁
              </button>
              <button
                class="rounded p-1 text-sm text-muted hover:bg-surface-hover hover:text-primary"
                title="Configure tools"
                type="button"
              >
                🔧
              </button>
              <button
                class="rounded p-1 text-sm text-muted hover:bg-surface-hover hover:text-primary"
                title="Add attachments"
                onClick={handleAddAttachment}
                type="button"
              >
                📎
              </button>
            </div>

            <div class="flex items-center space-x-2">
              <div class="flex items-center space-x-1 text-xs text-secondary">
                <div
                  class="h-2 w-2 rounded-full bg-status-success"
                  title="Context: 2.3K tokens | TPS: 45 | Cost: $0.02"
                />
                <span class="hidden sm:inline">2.3K</span>
              </div>

              <div class="relative">
                <select class="h-6 appearance-none cursor-pointer border-0 bg-transparent text-xs text-muted pr-5 focus:text-primary focus:outline-none">
                  <option>GPT-4</option>
                  <option>Claude-3</option>
                  <option>Gemini Pro</option>
                </select>
                <svg
                  class="pointer-events-none absolute right-0 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M19 9l-7 7-7-7"
                  />
                </svg>
              </div>
            </div>
          </div>

          {/* Attachments preview */}
          <Show when={attachments().length > 0}>
            <div class="mb-2 flex flex-wrap gap-2 px-1">
              <For each={attachments()}>
                {attachment => (
                  <div class="flex items-center space-x-1 rounded bg-surface-hover px-2 py-1 text-xs">
                    <span>{attachment.name}</span>
                    <button
                      onClick={() => handleRemoveAttachment(attachment.id)}
                      class="text-muted hover:text-status-error"
                      title="Remove attachment"
                      type="button"
                    >
                      ×
                    </button>
                  </div>
                )}
              </For>
            </div>
          </Show>

          {/* Textarea and send button */}
          <div class="flex">
            <div class="relative flex-1">
              <textarea
                ref={textareaRef}
                class="flex-1 resize-none rounded-l border border-bdr bg-surface-card px-3 py-2 text-sm focus:border-transparent focus:outline-none focus:ring-2 focus:ring-brand-primary"
                placeholder="Type your message... (Enter to send, Shift+Enter for new line)"
                rows="2"
                value={content()}
                onInput={handleInput}
                onKeyDown={handleKeyPress}
              />

              {/* Autocomplete dropdown (basic implementation) */}
              <Show when={autocompleteState().isVisible}>
                <div class="popup-surface absolute bottom-full left-0 mb-1 max-h-48 w-full overflow-auto">
                  <For each={autocompleteState().suggestions}>
                    {(suggestion, index) => (
                      <div
                        class={`cursor-pointer px-3 py-1 text-sm ${
                          index() === autocompleteState().selectedIndex
                            ? 'bg-brand-primary text-inverse'
                            : 'hover:bg-surface-hover'
                        }`}
                        onClick={() => {
                          vm.selectAutocompleteSuggestion(index());
                          vm.acceptAutocompleteSuggestion();
                          if (textareaRef) {
                            textareaRef.value = vm.content;
                          }
                          setContent(vm.content);
                          setAutocompleteState({ ...vm.autocompleteState });
                        }}
                      >
                        {suggestion}
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </div>

            <button
              class={`rounded-r px-4 py-2 focus:outline-none focus:ring-2 focus:ring-brand-primary ${
                isSendEnabled()
                  ? 'bg-brand-primary text-inverse hover:bg-brand-hover'
                  : 'cursor-not-allowed bg-surface-hover text-muted'
              }`}
              onClick={handleSendClick}
              disabled={!isSendEnabled()}
              type="button"
            >
              Send
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
