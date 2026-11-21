/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LlmRequestCard -- Activity card for LLM API request events.
 *
 * Has two rendering modes driven by the LlmRequestVM:
 *
 * **Card mode** (session-tied requests): Compact bordered card with model badge,
 * token counts, tool-call indicator, and truncated response summary. Not wrapped
 * in ActivityCard -- uses a custom 2-row layout for density.
 *
 * **Inline mode** (auxiliary requests): Compact single-line row that is NOT
 * wrapped in ActivityCard. Clicking opens the LlmRequestDetailModal.
 */
import { createSignal, Show, type JSX } from 'solid-js';
import { LlmRequestVM } from '../../../viewmodel/llm-request-vm.js';
import type { LlmRequestEvent } from '../../../api.js';
import { LlmRequestDetailModal } from '../LlmRequestDetailModal.js';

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
  /** "Open in RAW LLM": the task page's RAW LLM view at this call (LTV-AREQ7). */
  onOpenInRawLlm?: () => void;
}

/** The card's link to the RAW LLM view at this call; it does not open the card's dialog. */
function OpenInRawLlm(props: { onOpen: () => void }): JSX.Element {
  return (
    <button
      type="button"
      class="rounded px-1.5 py-0.5 text-[10px] text-brand hover:bg-brand/10"
      data-testid="llm-request-open-raw-llm"
      title="This call in the RAW LLM view"
      onClick={event => {
        event.stopPropagation();
        props.onOpen();
      }}
    >
      Open in RAW LLM
    </button>
  );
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
          class="flex items-center gap-2 px-3 py-1 text-xs text-gray-500 hover:text-gray-400 hover:bg-white/5 border border-bdr-subtle rounded bg-surface-overlay/30 cursor-pointer transition-colors"
          onClick={() => setIsModalOpen(true)}
          data-testid="llm-request-inline"
        >
          <span class="text-purple-400/60">{'\u25CF'}</span>
          <span class="font-mono" title={props.model}>
            {vm().inlineLabel}
          </span>
          <Show when={vm().hasToolCalls}>
            <span class="text-blue-400/60">tools</span>
          </Show>
          <Show when={props.onOpenInRawLlm}>
            <span class="flex-1" />
            <OpenInRawLlm onOpen={props.onOpenInRawLlm!} />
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
  // Card mode (session-tied requests) — compact 2-row layout
  // -------------------------------------------------------------------------

  return (
    <>
      <div
        class={`border border-bdr rounded-lg px-3 py-2 bg-surface-overlay cursor-pointer hover:bg-surface-hover/40 transition-colors duration-150 ${props.isDimmed ? 'opacity-50 grayscale-[30%]' : ''}`}
        onClick={() => setIsModalOpen(true)}
        data-testid="llm-request-card"
      >
        <div class="flex items-center gap-2 text-xs">
          <span class="text-purple-400">{'\uD83D\uDD2E'}</span>
          <span
            class="font-mono text-purple-400 bg-purple-400/10 px-1.5 py-0.5 rounded"
            title={props.model}
            data-testid="llm-request-model"
          >
            {vm().shortModel}
          </span>
          <span class="text-text-ghost">{vm().tokenSummary}</span>
          <Show when={vm().hasToolCalls}>
            <span class="text-blue-400/80 bg-blue-400/10 px-1 py-0.5 rounded text-[10px]">
              tools
            </span>
          </Show>
          <span class="flex-1" />
          <Show when={props.onOpenInRawLlm}>
            <OpenInRawLlm onOpen={props.onOpenInRawLlm!} />
          </Show>
          <span class="text-text-ghost text-[10px]">{props.timestamp}</span>
        </div>
        <Show when={vm().responseSummary}>
          <p class="text-xs text-text-secondary mt-1 line-clamp-1">{vm().responseSummary}</p>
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
