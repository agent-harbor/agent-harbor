/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LlmRequestDetailModal -- Modal for examining LLM request details.
 *
 * Shows model, type, message count, token breakdown, tool calls, timestamp,
 * and the full (untruncated) response summary. Follows the same overlay
 * pattern as OutputInspectionModal.
 */

import { Show, onCleanup, onMount, type JSX } from 'solid-js';
import { modelLabel } from '../../lib/model-display-name.js';

// =============================================================================
// Types
// =============================================================================

export interface LlmRequestDetailModalProps {
  /** LLM model name */
  model: string;
  /** Number of messages in the conversation */
  messageCount: number;
  /** Full response summary (not truncated) */
  responseSummary: string;
  /** Whether the response included tool calls */
  hasToolCalls: boolean;
  /** Number of input tokens consumed */
  inputTokens: number;
  /** Number of output tokens generated */
  outputTokens: number;
  /** Whether this request is tied to the main session */
  isSessionTied: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Callback when the modal should close */
  onClose: () => void;
}

// =============================================================================
// Component
// =============================================================================

export function LlmRequestDetailModal(props: LlmRequestDetailModalProps): JSX.Element {
  const totalTokens = () => props.inputTokens + props.outputTokens;

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      props.onClose();
    }
  };

  onMount(() => {
    document.addEventListener('keydown', handleKeyDown);
  });
  onCleanup(() => {
    document.removeEventListener('keydown', handleKeyDown);
  });

  return (
    <div
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-sm"
      onClick={() => props.onClose()}
      data-testid="llm-request-detail-overlay"
    >
      {/* Modal panel */}
      <div
        class="popup-surface max-w-2xl w-full mx-4 overflow-hidden"
        onClick={e => e.stopPropagation()}
        data-testid="llm-request-detail-modal"
      >
        {/* Header */}
        <div class="flex items-center justify-between px-4 py-3 border-b border-bdr">
          <h2 class="text-sm font-medium text-primary">LLM Request Details</h2>
          <button
            onClick={() => props.onClose()}
            class="p-1.5 rounded text-secondary hover:text-heading hover:bg-surface-hover transition-colors duration-200"
            title="Close"
            aria-label="Close modal"
            data-testid="close-button"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M6 18L18 6M6 6l12 12"
              />
            </svg>
          </button>
        </div>

        {/* Body */}
        <div class="px-4 py-4 space-y-3">
          {/* Detail rows */}
          <div class="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2">
            <span class="text-text-muted font-normal text-xs">Model</span>
            <span class="font-mono text-text-primary font-medium text-sm" title={props.model}>
              {modelLabel(props.model)}
            </span>

            <span class="text-text-muted font-normal text-xs">Type</span>
            <span class="text-text-primary font-medium text-sm">
              {props.isSessionTied ? 'Session-tied' : 'Auxiliary'}
            </span>

            <span class="text-text-muted font-normal text-xs">Messages</span>
            <span class="text-text-primary font-medium text-sm">
              {props.messageCount} message{props.messageCount !== 1 ? 's' : ''} in conversation
            </span>

            <span class="text-text-muted font-normal text-xs">Tokens</span>
            <span class="text-text-primary font-medium text-sm">
              {props.inputTokens.toLocaleString('en-US')} in /{' '}
              {props.outputTokens.toLocaleString('en-US')} out (
              {totalTokens().toLocaleString('en-US')} total)
            </span>

            <span class="text-text-muted font-normal text-xs">Tool Calls</span>
            <span class="text-text-primary font-medium text-sm">
              {props.hasToolCalls ? 'Yes' : 'No'}
            </span>

            <span class="text-text-muted font-normal text-xs">Timestamp</span>
            <span class="font-mono text-text-primary font-medium text-sm">{props.timestamp}</span>
          </div>

          {/* Response summary */}
          <Show when={props.responseSummary}>
            <div class="pt-2 border-t border-bdr">
              <h3 class="text-xs font-medium text-muted mb-2">Response Summary</h3>
              <p class="text-sm text-secondary whitespace-pre-wrap">{props.responseSummary}</p>
            </div>
          </Show>
        </div>

        {/* Footer */}
        <div class="px-4 py-2 border-t border-bdr bg-surface-overlay/50 text-xs text-muted text-right">
          Press <kbd class="px-1 py-0.5 bg-surface-hover rounded text-secondary">Esc</kbd> to close
        </div>
      </div>
    </div>
  );
}

export default LlmRequestDetailModal;
