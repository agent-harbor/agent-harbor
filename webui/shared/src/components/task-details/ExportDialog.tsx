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
 * The frame is the shared Modal (POP-19 to POP-23, POP-30).
 */

import { createSignal, createMemo, Show, For, type JSX } from 'solid-js';

import {
  ConversationExportVM,
  type ExportFormat,
  type ConversationData,
  DEFAULT_EXPORT_OPTIONS,
} from '../../viewmodel/conversation-export-vm.js';
import { Modal } from '../common/Modal.js';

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

  const busy = () => exportState() === 'exporting';
  const empty = () => props.conversation.messages.length === 0;

  return (
    <Modal
      title="Export Conversation"
      subtitle={props.conversation.title || 'Untitled conversation'}
      onClose={handleClose}
      dismissible={!busy()}
      size="sm"
      testId="export-dialog"
      backdropTestId="export-dialog-overlay"
      closeTestId="close-button"
      closeLabel="Close dialog"
      bodyClass="space-y-5 px-5 py-4"
      footerStart={
        <Show
          when={exportState() === 'idle' || exportState() === 'error'}
          fallback={
            <Show when={exportState() === 'completed'}>
              <span class="flex items-center gap-1 text-status-success">
                <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
          <Show when={!empty()} fallback="Nothing to export yet">
            Estimated size: {estimatedSize()}
          </Show>
        </Show>
      }
      footer={
        <>
          <button
            type="button"
            onClick={handleClose}
            disabled={busy()}
            class="btn btn-secondary"
            data-testid="cancel-button"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={handleExport}
            disabled={busy() || empty() || exportState() === 'completed'}
            class="btn btn-primary"
            data-testid="export-button"
          >
            <Show
              when={!busy()}
              fallback={
                <>
                  <svg class="h-4 w-4 animate-spin" fill="none" viewBox="0 0 24 24">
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
              <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
        </>
      }
    >
      <>
        {/* Format selection */}
        <div>
          <label class="mb-2 block text-[11px] font-semibold uppercase tracking-[0.04em] text-secondary">
            Export Format
          </label>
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
                          ? 'border-brand-primary bg-brand-primary/10 text-heading'
                          : 'border-bdr-interactive text-secondary hover:bg-surface-hover hover:text-primary'
                      }
                      disabled:opacity-50 disabled:cursor-not-allowed
                    `}
                  aria-pressed={selectedFormat() === option.value}
                  data-testid={`format-option-${option.value}`}
                >
                  {option.icon()}
                  <span class="mt-2 text-sm font-medium">{option.label}</span>
                  <span class="mt-0.5 text-xs text-secondary">{option.description}</span>
                </button>
              )}
            </For>
          </div>
        </div>

        {/* Export options */}
        <div>
          <label class="mb-2 block text-[11px] font-semibold uppercase tracking-[0.04em] text-secondary">
            Include
          </label>
          <div class="space-y-2">
            {/* Timestamps */}
            <label class="flex cursor-pointer items-center gap-3 rounded px-2 py-1.5 hover:bg-surface-hover/50">
              <input
                type="checkbox"
                checked={includeTimestamps()}
                onChange={e => setIncludeTimestamps(e.currentTarget.checked)}
                disabled={exportState() === 'exporting'}
                class="h-4 w-4"
                data-testid="option-timestamps"
              />
              <div>
                <span class="text-sm text-primary">Timestamps</span>
                <p class="text-xs text-secondary">Show when each message was sent</p>
              </div>
            </label>

            {/* Metadata */}
            <label class="flex cursor-pointer items-center gap-3 rounded px-2 py-1.5 hover:bg-surface-hover/50">
              <input
                type="checkbox"
                checked={includeMetadata()}
                onChange={e => setIncludeMetadata(e.currentTarget.checked)}
                disabled={exportState() === 'exporting'}
                class="h-4 w-4"
                data-testid="option-metadata"
              />
              <div>
                <span class="text-sm text-primary">Metadata</span>
                <p class="text-xs text-secondary">Repository, branch, and session info</p>
              </div>
            </label>

            {/* Tool executions */}
            <label class="flex cursor-pointer items-center gap-3 rounded px-2 py-1.5 hover:bg-surface-hover/50">
              <input
                type="checkbox"
                checked={includeToolExecutions()}
                onChange={e => setIncludeToolExecutions(e.currentTarget.checked)}
                disabled={exportState() === 'exporting'}
                class="h-4 w-4"
                data-testid="option-tools"
              />
              <div>
                <span class="text-sm text-primary">Tool executions</span>
                <p class="text-xs text-secondary">Commands, file reads, and other actions</p>
              </div>
            </label>

            {/* Thoughts */}
            <label class="flex cursor-pointer items-center gap-3 rounded px-2 py-1.5 hover:bg-surface-hover/50">
              <input
                type="checkbox"
                checked={includeThoughts()}
                onChange={e => setIncludeThoughts(e.currentTarget.checked)}
                disabled={exportState() === 'exporting'}
                class="h-4 w-4"
                data-testid="option-thoughts"
              />
              <div>
                <span class="text-sm text-primary">Agent thoughts</span>
                <p class="text-xs text-secondary">Reasoning and analysis steps</p>
              </div>
            </label>

            {/* System messages */}
            <label class="flex cursor-pointer items-center gap-3 rounded px-2 py-1.5 hover:bg-surface-hover/50">
              <input
                type="checkbox"
                checked={includeSystemMessages()}
                onChange={e => setIncludeSystemMessages(e.currentTarget.checked)}
                disabled={exportState() === 'exporting'}
                class="h-4 w-4"
                data-testid="option-system"
              />
              <div>
                <span class="text-sm text-primary">System messages</span>
                <p class="text-xs text-secondary">Internal system prompts and configuration</p>
              </div>
            </label>
          </div>
        </div>
      </>

      {/* Error message */}
      <Show when={exportError()}>
        <div
          class="rounded-md border border-status-error/40 bg-status-error/10 px-3 py-2 text-sm text-status-error"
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
    </Modal>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ExportDialog;
