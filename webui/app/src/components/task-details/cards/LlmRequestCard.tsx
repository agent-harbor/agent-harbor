/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LlmRequestCard -- Activity card for LLM API request events.
 *
 * Has two rendering modes driven by the LlmRequestVM:
 *
 * **Card mode** (session-tied requests): Full ActivityCard with model badge,
 * token counts, response summary, and tool-call indicator.
 *
 * **Inline mode** (auxiliary requests): Compact single-line row that is NOT
 * wrapped in ActivityCard. Clicking opens the LlmRequestDetailModal.
 */
import { createSignal, Show, type JSX } from 'solid-js';
import { LlmRequestVM } from '~/viewmodel/llm-request-vm';
import type { LlmRequestEvent } from '~/lib/api';
import { ActivityCard } from '../ActivityCard';
import { LlmRequestDetailModal } from '../LlmRequestDetailModal';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the LlmRequestCard component.
 *
 * Accepts the raw LlmRequestEvent content plus display metadata.
 * The component constructs an LlmRequestVM internally.
 */
export interface LlmRequestCardProps {
  /** LLM model name (e.g. "claude-opus-4-20250514") */
  model: string;
  /** Number of messages in the request */
  messageCount: number;
  /** Brief summary of the LLM response */
  responseSummary: string;
  /** Whether the response included tool calls */
  hasToolCalls: boolean;
  /** Number of input tokens consumed */
  inputTokens: number;
  /** Number of output tokens generated */
  outputTokens: number;
  /** Whether this request is tied to the main session (vs auxiliary) */
  isSessionTied: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Raw numeric timestamp from the event (epoch ms) */
  rawTimestamp?: number;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

// =============================================================================
// Component
// =============================================================================

/**
 * Activity card for LLM API request events.
 *
 * Renders in two modes based on `isSessionTied`:
 * - **Card mode**: Full activity card with model badge, tokens, response summary.
 * - **Inline mode**: Compact single-line row for auxiliary requests.
 *
 * Both modes can open a detail modal on click.
 */
export function LlmRequestCard(props: LlmRequestCardProps): JSX.Element {
  const [isModalOpen, setIsModalOpen] = createSignal(false);

  // Build the event object for the VM
  const event = (): LlmRequestEvent => ({
    type: 'llm_request' as const,
    model: props.model,
    messageCount: props.messageCount,
    responseSummary: props.responseSummary,
    hasToolCalls: props.hasToolCalls,
    inputTokens: props.inputTokens,
    outputTokens: props.outputTokens,
    isSessionTied: props.isSessionTied,
    timestamp: props.rawTimestamp ?? Date.now(),
  });

  const vm = () => new LlmRequestVM(event());

  // -------------------------------------------------------------------------
  // Inline mode (auxiliary requests)
  // -------------------------------------------------------------------------

  if (!props.isSessionTied) {
    return (
      <>
        <div
          class="flex items-center gap-2 px-3 py-1 text-xs text-gray-500 hover:text-gray-400 hover:bg-white/5 cursor-pointer rounded transition-colors"
          onClick={() => setIsModalOpen(true)}
          data-testid="llm-request-inline"
        >
          <span class="text-purple-400/60">{'\u25CF'}</span>
          <span class="font-mono">{vm().inlineLabel}</span>
          <Show when={vm().hasToolCalls}>
            <span class="text-blue-400/60">tools</span>
          </Show>
        </div>

        <Show when={isModalOpen()}>
          <LlmRequestDetailModal
            model={props.model}
            messageCount={props.messageCount}
            responseSummary={props.responseSummary}
            hasToolCalls={props.hasToolCalls}
            inputTokens={props.inputTokens}
            outputTokens={props.outputTokens}
            isSessionTied={props.isSessionTied}
            timestamp={props.timestamp}
            onClose={() => setIsModalOpen(false)}
          />
        </Show>
      </>
    );
  }

  // -------------------------------------------------------------------------
  // Card mode (session-tied requests)
  // -------------------------------------------------------------------------

  return (
    <>
      <ActivityCard
        type="llm-request"
        title={vm().title}
        timestamp={props.timestamp}
        isDimmed={props.isDimmed ?? false}
      >
        <div
          class="space-y-2 cursor-pointer"
          onClick={() => setIsModalOpen(true)}
          data-testid="llm-request-card"
        >
          <div class="flex items-center gap-3 text-xs">
            <span class="font-mono text-purple-400 bg-purple-400/10 px-1.5 py-0.5 rounded">
              {vm().shortModel}
            </span>
            <span class="text-gray-500">{vm().tokenSummary}</span>
            <Show when={vm().hasToolCalls}>
              <span class="text-blue-400 bg-blue-400/10 px-1.5 py-0.5 rounded">tool calls</span>
            </Show>
          </div>
          <Show when={vm().responseSummary}>
            <p class="text-sm text-gray-400 line-clamp-2">{vm().responseSummary}</p>
          </Show>
        </div>
      </ActivityCard>

      <Show when={isModalOpen()}>
        <LlmRequestDetailModal
          model={props.model}
          messageCount={props.messageCount}
          responseSummary={props.responseSummary}
          hasToolCalls={props.hasToolCalls}
          inputTokens={props.inputTokens}
          outputTokens={props.outputTokens}
          isSessionTied={props.isSessionTied}
          timestamp={props.timestamp}
          onClose={() => setIsModalOpen(false)}
        />
      </Show>
    </>
  );
}
