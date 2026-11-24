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

import { Show, type JSX } from 'solid-js';
import { modelLabel } from '../../lib/model-display-name.js';
import { Modal } from '../common/Modal.js';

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
  const label = 'text-[11px] font-medium text-secondary';
  const value = 'text-[13px] text-primary tabular-nums';

  return (
    <Modal
      title="LLM Request Details"
      subtitle={props.isSessionTied ? 'Session-tied request' : 'Auxiliary request'}
      onClose={() => props.onClose()}
      size="md"
      testId="llm-request-detail-modal"
      backdropTestId="llm-request-detail-overlay"
      closeTestId="close-button"
      bodyClass="space-y-4 px-5 py-4"
      footerStart={
        <>
          <kbd class="font-semibold text-secondary">Esc</kbd> Close
        </>
      }
      footer={
        <button type="button" class="btn btn-secondary" onClick={() => props.onClose()}>
          Close
        </button>
      }
    >
      {/* Detail rows */}
      <div class="grid grid-cols-[auto_1fr] items-baseline gap-x-6 gap-y-2">
        <span class={label}>Model</span>
        <span class={`${value} font-medium`} title={props.model}>
          {modelLabel(props.model)}
        </span>

        <span class={label}>Type</span>
        <span class={value}>{props.isSessionTied ? 'Session-tied' : 'Auxiliary'}</span>

        <span class={label}>Messages</span>
        <span class={value}>
          {props.messageCount} message{props.messageCount !== 1 ? 's' : ''} in conversation
        </span>

        <span class={label}>Tokens</span>
        <span class={value}>
          {props.inputTokens.toLocaleString('en-US')} in /{' '}
          {props.outputTokens.toLocaleString('en-US')} out ({totalTokens().toLocaleString('en-US')}{' '}
          total)
        </span>

        <span class={label}>Tool Calls</span>
        <span class={value}>{props.hasToolCalls ? 'Yes' : 'No'}</span>

        <span class={label}>Timestamp</span>
        <span class={value}>{props.timestamp}</span>
      </div>

      {/* Response summary */}
      <Show when={props.responseSummary}>
        <div class="border-t border-bdr pt-3">
          <h3 class="mb-2 font-manrope text-[11px] font-semibold uppercase tracking-[0.04em] text-secondary">
            Response Summary
          </h3>
          <p class="max-w-[66ch] whitespace-pre-wrap text-sm leading-relaxed text-primary">
            {props.responseSummary}
          </p>
        </div>
      </Show>
    </Modal>
  );
}

export default LlmRequestDetailModal;
