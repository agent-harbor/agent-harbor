/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LlmRequestCard -- Activity card for LLM API request events.
 *
 * Shows model, token counts, response summary. Visual distinction between
 * session-tied (normal style) and auxiliary (muted/collapsed) requests.
 */
import { Show, type JSX } from 'solid-js';
import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the LlmRequestCard component.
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
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

// =============================================================================
// Component
// =============================================================================

/**
 * Activity card for LLM API request events.
 *
 * Renders model badge, token counts, optional tool-call indicator, and
 * response summary. Auxiliary (non-session-tied) requests are visually
 * muted to keep focus on the main conversation flow.
 */
export function LlmRequestCard(props: LlmRequestCardProps): JSX.Element {
  const totalTokens = () => props.inputTokens + props.outputTokens;
  const title = () => {
    const prefix = props.isSessionTied ? 'LLM Request' : 'Auxiliary Request';
    return `${prefix} \u2192 ${props.model} (${totalTokens().toLocaleString()} tokens)`;
  };

  return (
    <ActivityCard
      type="llm-request"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div
        class={`space-y-2 ${props.isSessionTied ? '' : 'opacity-60'}`}
        data-testid="llm-request-card"
      >
        <div class="flex items-center gap-3 text-xs">
          <span class="font-mono text-purple-400 bg-purple-400/10 px-1.5 py-0.5 rounded">
            {props.model}
          </span>
          <span class="text-gray-500">
            {props.inputTokens.toLocaleString()} in / {props.outputTokens.toLocaleString()} out
          </span>
          <Show when={props.hasToolCalls}>
            <span class="text-blue-400 bg-blue-400/10 px-1.5 py-0.5 rounded">tool calls</span>
          </Show>
          <Show when={!props.isSessionTied}>
            <span class="text-gray-500 bg-gray-500/10 px-1.5 py-0.5 rounded italic">
              auxiliary
            </span>
          </Show>
        </div>
        <Show when={props.responseSummary}>
          <p class="text-sm text-gray-400 line-clamp-2">{props.responseSummary}</p>
        </Show>
      </div>
    </ActivityCard>
  );
}
