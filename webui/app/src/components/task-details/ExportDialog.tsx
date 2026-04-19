/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ExportDialog -- Modal for exporting conversations in various formats.
 *
 * This component provides a dialog for exporting conversations:
 * - Format selection (Markdown, PDF, JSON)
 * - Export options (timestamps, system messages, etc.)
 * - Progress indicator during export
 * - Download handling
 *
 * **M19 Implementation**: Export conversations as markdown/PDF (WebUI-PRD lines 363-366).
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent, buttons)
 * - Background: gray-900 (modal body)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, createMemo, Show, For, type JSX } from 'solid-js';

import {
  ConversationExportVM,
  type ExportFormat,
  type ConversationData,
  DEFAULT_EXPORT_OPTIONS,
} from '~/viewmodel/conversation-export-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ExportDialog component.
 */
export interface ExportDialogProps {
  /** Whether the dialog is open */
  isOpen: boolean;
  /** Callback when the dialog should close */
  onClose: () => void;
  /** Conversation data to export */
  conversation: ConversationData;
  /** Callback when export is complete */
  onExportComplete?: (filename: string) => void;
}

/**
 * Format option configuration.
 */
interface FormatOption {
  value: ExportFormat;
  label: string;
  description: string;
  icon: () => JSX.Element;
}

// =============================================================================
// Format Options
// =============================================================================

/**
 * Available export format options.
 */
const FORMAT_OPTIONS: FormatOption[] = [
  {
    value: 'markdown',
    label: 'Markdown',
    description: 'Plain text format, readable everywhere',
    icon: () => (
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M7 21h10a2 2 0 002-2V9.414a1 1 0 00-.293-.707l-5.414-5.414A1 1 0 0012.586 3H7a2 2 0 00-2 2v14a2 2 0 002 2z"
        />
      </svg>
    ),
  },
  {
    value: 'pdf',
    label: 'PDF',
    description: 'Formatted document for sharing',
    icon: () => (
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
        />
      </svg>
    ),
  },
  {
    value: 'json',
    label: 'JSON',
    description: 'Structured data for processing',
    icon: () => (
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M10 20l4-16m4 4l4 4-4 4M6 16l-4-4 4-4"
        />
      </svg>
    ),
  },
];

// =============================================================================
// Component
// =============================================================================

/**
 * ExportDialog component for exporting conversations.
 *
 * Features:
 * - Format selection with visual cards
 * - Checkbox options for content inclusion
 * - Estimated file size
 * - Progress indicator during export
 * - Error handling with retry
 */
export function ExportDialog(props: ExportDialogProps): JSX.Element {
  // Create the export ViewModel
  const vm = new ConversationExportVM({
    onExportComplete: result => {
      if (props.onExportComplete) {
        props.onExportComplete(result.filename);
      }
    },
  });

  // Local state for options
  const [includeTimestamps, setIncludeTimestamps] = createSignal(
    DEFAULT_EXPORT_OPTIONS.includeTimestamps,
  );
  const [includeSystemMessages, setIncludeSystemMessages] = createSignal(
    DEFAULT_EXPORT_OPTIONS.includeSystemMessages,
  );
  const [includeToolExecutions, setIncludeToolExecutions] = createSignal(
    DEFAULT_EXPORT_OPTIONS.includeToolExecutions,
  );
  const [includeThoughts, setIncludeThoughts] = createSignal(
    DEFAULT_EXPORT_OPTIONS.includeThoughts,
  );
  const [includeMetadata, setIncludeMetadata] = createSignal(
    DEFAULT_EXPORT_OPTIONS.includeMetadata,
  );

  // Track export state
  const [exportState, setExportState] = createSignal<'idle' | 'exporting' | 'completed' | 'error'>(
    'idle',
  );
  const [exportError, setExportError] = createSignal<string | null>(null);
  const [selectedFormat, setSelectedFormat] = createSignal<ExportFormat>('markdown');

  // Compute estimated size
  const estimatedSize = createMemo(() => {
    return vm.getReadableSize(props.conversation);
  });

  // Update VM when options change
  const updateVMOptions = () => {
    vm.setOptions({
      includeTimestamps: includeTimestamps(),
      includeSystemMessages: includeSystemMessages(),
      includeToolExecutions: includeToolExecutions(),
      includeThoughts: includeThoughts(),
      includeMetadata: includeMetadata(),
    });
  };

  // Handle format selection
  const handleFormatSelect = (format: ExportFormat) => {
    setSelectedFormat(format);
    vm.setFormat(format);
  };

  // Handle export
  const handleExport = async () => {
    updateVMOptions();
    setExportState('exporting');
    setExportError(null);

    try {
      const success = await vm.exportAndDownload(props.conversation);

      if (success) {
        setExportState('completed');
        // Auto-close after short delay
        setTimeout(() => {
          props.onClose();
          setExportState('idle');
        }, 1500);
      } else {
        setExportState('error');
        setExportError(vm.error || 'Export failed');
      }
    } catch (err) {
      setExportState('error');
      setExportError(err instanceof Error ? err.message : 'Export failed');
    }
  };

  // Handle close
  const handleClose = () => {
    if (exportState() !== 'exporting') {
      props.onClose();
      setExportState('idle');
      setExportError(null);
    }
  };

  // Don't render if not open
  if (!props.isOpen) {
    return <></>;
  }

  return (
    <div
      class={`
        fixed inset-0 z-50
        flex items-center justify-center
        bg-black/50 backdrop-blur-sm
      `}
      onClick={handleClose}
      data-testid="export-dialog-overlay"
    >
      {/* Dialog panel */}
      <div
        class={`
          w-full max-w-lg
          bg-surface-overlay border border-default
          rounded-lg shadow-2xl
          overflow-hidden
        `}
        onClick={e => e.stopPropagation()}
        data-testid="export-dialog"
      >
        {/* Header */}
        <div
          class={`
            flex items-center justify-between
            px-6 py-4
            border-b border-default
          `}
        >
          <div>
            <h2 class="text-lg font-semibold text-heading">Export Conversation</h2>
            <p class="text-sm text-secondary mt-0.5">
              {props.conversation.title || 'Untitled conversation'}
            </p>
          </div>

          <button
            onClick={handleClose}
            disabled={exportState() === 'exporting'}
            class={`
              p-1 rounded
              text-secondary
              hover:text-heading hover:bg-surface-hover
              transition-colors duration-200
              disabled:opacity-50 disabled:cursor-not-allowed
            `}
            title="Close"
            aria-label="Close dialog"
            data-testid="close-button"
          >
            <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M6 18L18 6M6 6l12 12"
              />
            </svg>
          </button>
        </div>

        {/* Content */}
        <div class="px-6 py-4 space-y-6">
          {/* Format selection */}
          <div>
            <label class="block text-sm font-medium text-primary mb-3">Export Format</label>
            <div class="grid grid-cols-3 gap-3">
              <For each={FORMAT_OPTIONS}>
                {option => (
                  <button
                    onClick={() => handleFormatSelect(option.value)}
                    disabled={exportState() === 'exporting'}
                    class={`
                      flex flex-col items-center
                      p-3 rounded-lg
                      border
                      transition-all duration-200
                      ${
                        selectedFormat() === option.value
                          ? 'bg-cyan-500/10 border-cyan-500/50 text-cyan-400'
                          : 'bg-surface-hover/50 border-default text-secondary hover:border-default hover:text-primary'
                      }
                      disabled:opacity-50 disabled:cursor-not-allowed
                    `}
                    data-testid={`format-option-${option.value}`}
                  >
                    {option.icon()}
                    <span class="mt-2 text-sm font-medium">{option.label}</span>
                    <span class="mt-0.5 text-xs text-muted">{option.description}</span>
                  </button>
                )}
              </For>
            </div>
          </div>

          {/* Export options */}
          <div>
            <label class="block text-sm font-medium text-primary mb-3">Include</label>
            <div class="space-y-2">
              {/* Timestamps */}
              <label
                class={`
                  flex items-center gap-3
                  p-2 rounded
                  hover:bg-surface-hover/50
                  cursor-pointer
                `}
              >
                <input
                  type="checkbox"
                  checked={includeTimestamps()}
                  onChange={e => setIncludeTimestamps(e.currentTarget.checked)}
                  disabled={exportState() === 'exporting'}
                  class="w-4 h-4 rounded border-default text-cyan-500 focus:ring-cyan-500 focus:ring-offset-surface-overlay"
                  data-testid="option-timestamps"
                />
                <div>
                  <span class="text-sm text-primary">Timestamps</span>
                  <p class="text-xs text-muted">Show when each message was sent</p>
                </div>
              </label>

              {/* Metadata */}
              <label
                class={`
                  flex items-center gap-3
                  p-2 rounded
                  hover:bg-surface-hover/50
                  cursor-pointer
                `}
              >
                <input
                  type="checkbox"
                  checked={includeMetadata()}
                  onChange={e => setIncludeMetadata(e.currentTarget.checked)}
                  disabled={exportState() === 'exporting'}
                  class="w-4 h-4 rounded border-default text-cyan-500 focus:ring-cyan-500 focus:ring-offset-surface-overlay"
                  data-testid="option-metadata"
                />
                <div>
                  <span class="text-sm text-primary">Metadata</span>
                  <p class="text-xs text-muted">Repository, branch, and session info</p>
                </div>
              </label>

              {/* Tool executions */}
              <label
                class={`
                  flex items-center gap-3
                  p-2 rounded
                  hover:bg-surface-hover/50
                  cursor-pointer
                `}
              >
                <input
                  type="checkbox"
                  checked={includeToolExecutions()}
                  onChange={e => setIncludeToolExecutions(e.currentTarget.checked)}
                  disabled={exportState() === 'exporting'}
                  class="w-4 h-4 rounded border-default text-cyan-500 focus:ring-cyan-500 focus:ring-offset-surface-overlay"
                  data-testid="option-tools"
                />
                <div>
                  <span class="text-sm text-primary">Tool executions</span>
                  <p class="text-xs text-muted">Commands, file reads, and other actions</p>
                </div>
              </label>

              {/* Thoughts */}
              <label
                class={`
                  flex items-center gap-3
                  p-2 rounded
                  hover:bg-surface-hover/50
                  cursor-pointer
                `}
              >
                <input
                  type="checkbox"
                  checked={includeThoughts()}
                  onChange={e => setIncludeThoughts(e.currentTarget.checked)}
                  disabled={exportState() === 'exporting'}
                  class="w-4 h-4 rounded border-default text-cyan-500 focus:ring-cyan-500 focus:ring-offset-surface-overlay"
                  data-testid="option-thoughts"
                />
                <div>
                  <span class="text-sm text-primary">Agent thoughts</span>
                  <p class="text-xs text-muted">Reasoning and analysis steps</p>
                </div>
              </label>

              {/* System messages */}
              <label
                class={`
                  flex items-center gap-3
                  p-2 rounded
                  hover:bg-surface-hover/50
                  cursor-pointer
                `}
              >
                <input
                  type="checkbox"
                  checked={includeSystemMessages()}
                  onChange={e => setIncludeSystemMessages(e.currentTarget.checked)}
                  disabled={exportState() === 'exporting'}
                  class="w-4 h-4 rounded border-default text-cyan-500 focus:ring-cyan-500 focus:ring-offset-surface-overlay"
                  data-testid="option-system"
                />
                <div>
                  <span class="text-sm text-primary">System messages</span>
                  <p class="text-xs text-muted">Internal system prompts and configuration</p>
                </div>
              </label>
            </div>
          </div>
        </div>

        {/* Footer */}
        <div
          class={`
            flex items-center justify-between
            px-6 py-4
            border-t border-default
            bg-surface-overlay/50
          `}
        >
          {/* Estimated size */}
          <div class="text-sm text-muted">
            <Show
              when={exportState() === 'idle' || exportState() === 'error'}
              fallback={
                <Show when={exportState() === 'completed'}>
                  <span class="text-status-success flex items-center gap-1">
                    <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M5 13l4 4L19 7"
                      />
                    </svg>
                    Export complete!
                  </span>
                </Show>
              }
            >
              Estimated size: {estimatedSize()}
            </Show>
          </div>

          {/* Actions */}
          <div class="flex items-center gap-3">
            <button
              onClick={handleClose}
              disabled={exportState() === 'exporting'}
              class={`
                px-4 py-2 rounded
                text-sm font-medium
                bg-surface-hover text-primary
                hover:bg-surface-hover hover:text-heading
                transition-colors duration-200
                disabled:opacity-50 disabled:cursor-not-allowed
              `}
              data-testid="cancel-button"
            >
              Cancel
            </button>

            <button
              onClick={handleExport}
              disabled={exportState() === 'exporting' || exportState() === 'completed'}
              class={`
                px-4 py-2 rounded
                text-sm font-medium
                bg-cyan-500/20 text-brand-primary
                border border-cyan-500/50
                hover:bg-cyan-500/30
                transition-colors duration-200
                disabled:opacity-50 disabled:cursor-not-allowed
                flex items-center gap-2
              `}
              data-testid="export-button"
            >
              <Show
                when={exportState() !== 'exporting'}
                fallback={
                  <>
                    <svg class="w-4 h-4 animate-spin" fill="none" viewBox="0 0 24 24">
                      <circle
                        class="opacity-25"
                        cx="12"
                        cy="12"
                        r="10"
                        stroke="currentColor"
                        stroke-width="4"
                      />
                      <path
                        class="opacity-75"
                        fill="currentColor"
                        d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"
                      />
                    </svg>
                    <span>Exporting...</span>
                  </>
                }
              >
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-4l-4 4m0 0l-4-4m4 4V4"
                  />
                </svg>
                <span>Export & Download</span>
              </Show>
            </button>
          </div>
        </div>

        {/* Error message */}
        <Show when={exportError()}>
          <div
            class={`
              px-6 py-3
              bg-red-500/10 border-t border-red-500/30
              text-sm text-status-error
            `}
            data-testid="error-message"
          >
            <div class="flex items-center gap-2">
              <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M12 8v4m0 4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
                />
              </svg>
              <span>{exportError()}</span>
            </div>
          </div>
        </Show>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ExportDialog;
