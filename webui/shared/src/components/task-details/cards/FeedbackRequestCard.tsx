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
 * **Design**: the question accent tokens (--question-*) for a waiting
 * question, the shared .chip for its status and the shared .btn for Submit
 * (specs/Design-System/WebUI/feedback.md FB-24); "question", never
 * "feedback request", in what the user reads.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';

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
        return { text: 'Waiting', class: 'chip-warning' };
      case 'responded':
        return { text: 'Answered', class: 'chip-success' };
      case 'expired':
        return { text: 'Expired', class: 'chip-neutral' };
    }
  };

  return (
    <span class={`chip ${display().class}`} data-testid="feedback-status-badge">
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
      title="QUESTION"
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
      // A question card never clips its form: its Submit stays reachable.
      collapsedBodyClass=""
    >
      <div data-testid="feedback-request-card">
        {/* Status badge */}
        <div class="flex items-center justify-between mb-3">
          <div class="flex items-center gap-2">
            {/* Feedback icon */}
            <svg
              class="w-4 h-4 text-question-fg"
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
            <span class="text-sm font-medium text-question-fg">Question from the agent</span>
          </div>
          <StatusBadge status={props.status} />
        </div>

        {/* Question */}
        <div
          class={`
            px-4 py-3 rounded-lg mb-3
            ${isPending() ? 'border border-question-border bg-question-bg' : 'border border-bdr bg-surface-inset'}
          `}
          data-testid="feedback-question"
        >
          <p class="text-sm text-primary whitespace-pre-wrap break-words">{props.question}</p>
        </div>

        {/* Context block */}
        <Show when={props.context}>
          <div
            class="px-4 py-2 rounded-lg mb-3 bg-surface-inset border border-bdr"
            data-testid="feedback-context"
          >
            <p class="mb-1 text-xs font-medium text-secondary">Context</p>
            <p class="text-xs text-secondary whitespace-pre-wrap break-words">{props.context}</p>
          </div>
        </Show>

        {/* Responded state: show the response */}
        <Show when={!isPending() && props.response}>
          <div
            class="rounded-lg border border-bdr border-l-[3px] border-l-status-success bg-surface-inset px-4 py-3"
            data-testid="feedback-response-display"
          >
            <p class="mb-1 text-xs font-medium text-secondary">Your answer</p>
            <Show when={props.selectedChoice}>
              <p class="text-sm text-primary mb-1">
                <span class="text-secondary">Chosen: </span>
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
                <p class="text-xs font-medium text-secondary">Options</p>
                <For each={props.choices}>
                  {choice => (
                    <button
                      class={`
                        w-full text-left px-3 py-2 rounded-lg text-sm
                        border transition-all duration-200
                        focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand
                        cursor-pointer text-primary
                        ${
                          selectedChoice() === choice
                            ? 'bg-brand/10 border-brand'
                            : 'bg-surface-input border-bdr-interactive hover:bg-surface-hover'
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
                            ${selectedChoice() === choice ? 'border-brand' : 'border-bdr-interactive'}
                          `}
                        >
                          <Show when={selectedChoice() === choice}>
                            <span class="w-2 h-2 rounded-full bg-brand" />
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
                  bg-surface-input border border-bdr-interactive
                  text-primary placeholder:text-muted
                  focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand
                  resize-y min-h-[60px]
                  font-sans
                `}
                placeholder={
                  props.choices && props.choices.length > 0
                    ? 'Add a comment (optional)…'
                    : 'Type your answer…'
                }
                value={responseText()}
                onInput={e => setResponseText(e.currentTarget.value)}
                data-testid="feedback-response-input"
              />
            </div>

            {/* Submit button */}
            <div class="flex justify-end">
              <button
                type="button"
                class="btn btn-primary"
                disabled={!canSubmit()}
                onClick={handleSubmit}
                data-testid="feedback-submit-button"
              >
                Submit
              </button>
            </div>
          </div>
        </Show>

        {/* Expired state message */}
        <Show when={props.status === 'expired' && !props.response}>
          <div class="px-4 py-2 rounded-lg bg-surface-hover border border-bdr">
            <p class="text-xs text-muted italic">This question expired without an answer.</p>
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

export default FeedbackRequestCard;
