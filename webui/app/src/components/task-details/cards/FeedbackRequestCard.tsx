/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeedbackRequestCard -- Activity card for agent feedback requests.
 *
 * Renders a feedback request from the agent with:
 * - The agent's question displayed prominently
 * - Optional predefined choices as selectable options
 * - Free-text textarea for responses
 * - Submit button to send the response
 * - Status badge (pending/responded/expired)
 * - Optional context block for additional information
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Pending requests use border-brand-primary to draw attention
 * - Responded requests use status-success styling
 * - Typography: Manrope for UI
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Status of a feedback request.
 */
export type FeedbackRequestStatus = 'pending' | 'responded' | 'expired';

/**
 * Props for the FeedbackRequestCard component.
 */
export interface FeedbackRequestCardProps {
  /** The agent's question */
  question: string;
  /** Optional predefined choices */
  choices?: string[];
  /** Optional additional context */
  context?: string;
  /** Current status of the request */
  status: FeedbackRequestStatus;
  /** The response text (if already responded) */
  response?: string;
  /** The selected choice (if already responded with a choice) */
  selectedChoice?: string;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Callback when user submits a response */
  onSubmit?: (response: string, selectedChoice?: string) => void;
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Status badge showing the feedback request state.
 */
function StatusBadge(props: { status: FeedbackRequestStatus }): JSX.Element {
  const display = () => {
    switch (props.status) {
      case 'pending':
        return { text: 'Pending', class: 'bg-cyan-500/20 text-cyan-400 animate-pulse' };
      case 'responded':
        return { text: 'Responded', class: 'bg-green-500/20 text-green-400' };
      case 'expired':
        return { text: 'Expired', class: 'bg-gray-500/20 text-gray-400' };
    }
  };

  return (
    <span
      class={`inline-flex items-center px-2 py-0.5 rounded text-xs font-medium ${display().class}`}
      data-testid="feedback-status-badge"
    >
      {display().text}
    </span>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * FeedbackRequestCard component for rendering agent feedback requests.
 *
 * When the request is pending, shows an interactive form with optional choices
 * and a text input. When responded, shows the submitted response.
 */
export function FeedbackRequestCard(props: FeedbackRequestCardProps): JSX.Element {
  const [responseText, setResponseText] = createSignal('');
  const [selectedChoice, setSelectedChoice] = createSignal<string | undefined>(undefined);

  const isPending = () => props.status === 'pending';

  const handleSubmit = () => {
    if (!props.onSubmit) return;
    const text = responseText().trim() || selectedChoice() || '';
    if (!text) return;
    props.onSubmit(text, selectedChoice());
  };

  const canSubmit = () => {
    return isPending() && (responseText().trim().length > 0 || selectedChoice() !== undefined);
  };

  const handleCopy = () => {
    void navigator.clipboard.writeText(props.question);
  };

  return (
    <ActivityCard
      type="feedback"
      title="FEEDBACK REQUEST"
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="feedback-request-card">
        {/* Status badge */}
        <div class="flex items-center justify-between mb-3">
          <div class="flex items-center gap-2">
            {/* Feedback icon */}
            <svg
              class="w-4 h-4 text-cyan-400"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
              />
            </svg>
            <span class="text-sm text-cyan-300 font-medium">Agent is asking for input</span>
          </div>
          <StatusBadge status={props.status} />
        </div>

        {/* Question */}
        <div
          class={`
            px-4 py-3 rounded-lg mb-3
            ${isPending() ? 'bg-cyan-950/20 border border-cyan-500/30' : 'bg-surface-hover border border-default'}
          `}
          data-testid="feedback-question"
        >
          <p class="text-sm text-primary whitespace-pre-wrap break-words">{props.question}</p>
        </div>

        {/* Context block */}
        <Show when={props.context}>
          <div
            class="px-4 py-2 rounded-lg mb-3 bg-surface-hover border border-default"
            data-testid="feedback-context"
          >
            <p class="text-xs text-muted mb-1 font-medium uppercase tracking-wider">Context</p>
            <p class="text-xs text-secondary whitespace-pre-wrap break-words">{props.context}</p>
          </div>
        </Show>

        {/* Responded state: show the response */}
        <Show when={!isPending() && props.response}>
          <div
            class="px-4 py-3 rounded-lg bg-green-950/20 border border-green-800/30"
            data-testid="feedback-response-display"
          >
            <p class="text-xs text-green-400 mb-1 font-medium">Your response:</p>
            <Show when={props.selectedChoice}>
              <p class="text-sm text-primary mb-1">
                <span class="text-muted">Selected: </span>
                {props.selectedChoice}
              </p>
            </Show>
            <p class="text-sm text-primary whitespace-pre-wrap break-words">{props.response}</p>
          </div>
        </Show>

        {/* Pending state: show the response form */}
        <Show when={isPending()}>
          <div data-testid="feedback-response-form">
            {/* Choices */}
            <Show when={props.choices && props.choices.length > 0}>
              <div class="space-y-2 mb-3" data-testid="feedback-choices">
                <p class="text-xs text-muted font-medium uppercase tracking-wider">Options</p>
                <For each={props.choices}>
                  {choice => (
                    <button
                      class={`
                        w-full text-left px-3 py-2 rounded-lg text-sm
                        border transition-all duration-200
                        focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
                        cursor-pointer
                        ${
                          selectedChoice() === choice
                            ? 'bg-cyan-500/20 border-cyan-500/50 text-cyan-300'
                            : 'bg-surface-hover border-default text-secondary hover:border-cyan-500/30 hover:text-primary'
                        }
                      `}
                      onClick={() =>
                        setSelectedChoice(prev => (prev === choice ? undefined : choice))
                      }
                      data-testid="feedback-choice-button"
                    >
                      <span class="flex items-center gap-2">
                        <span
                          class={`
                            w-4 h-4 rounded-full border-2 flex items-center justify-center flex-shrink-0
                            ${selectedChoice() === choice ? 'border-cyan-400' : 'border-gray-600'}
                          `}
                        >
                          <Show when={selectedChoice() === choice}>
                            <span class="w-2 h-2 rounded-full bg-cyan-400" />
                          </Show>
                        </span>
                        {choice}
                      </span>
                    </button>
                  )}
                </For>
              </div>
            </Show>

            {/* Text input */}
            <div class="mb-3">
              <textarea
                class={`
                  w-full px-3 py-2 rounded-lg text-sm
                  bg-surface-hover border border-default
                  text-primary placeholder-muted
                  focus:border-cyan-500/50 focus:ring-1 focus:ring-cyan-500/30
                  focus:outline-none
                  resize-y min-h-[60px]
                  font-sans
                `}
                placeholder={
                  props.choices && props.choices.length > 0
                    ? 'Add additional context (optional)...'
                    : 'Type your response...'
                }
                value={responseText()}
                onInput={e => setResponseText(e.currentTarget.value)}
                data-testid="feedback-response-input"
              />
            </div>

            {/* Submit button */}
            <div class="flex justify-end">
              <button
                class={`
                  px-4 py-1.5 rounded-lg text-sm font-medium
                  transition-all duration-200
                  focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
                  ${
                    canSubmit()
                      ? 'bg-cyan-500/20 text-cyan-300 border border-cyan-500/40 hover:bg-cyan-500/30 hover:border-cyan-400/60 cursor-pointer'
                      : 'bg-surface-hover text-muted border border-default cursor-not-allowed'
                  }
                `}
                disabled={!canSubmit()}
                onClick={handleSubmit}
                data-testid="feedback-submit-button"
              >
                Submit Response
              </button>
            </div>
          </div>
        </Show>

        {/* Expired state message */}
        <Show when={props.status === 'expired' && !props.response}>
          <div class="px-4 py-2 rounded-lg bg-surface-hover border border-default">
            <p class="text-xs text-muted italic">
              This feedback request has expired without a response.
            </p>
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

export default FeedbackRequestCard;
