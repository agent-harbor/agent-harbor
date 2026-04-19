/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InstructionsCard -- Task entry card for user input with forking support.
 *
 * The InstructionsCard is where users provide instructions to the agent. Features include:
 * - Text area for user input
 * - Action bar with model selector, GO/STOP button, and options
 * - Submission states (idle, submitting, unconfirmed, confirmed)
 * - Fork positioning support (can be placed at fork point)
 * - Context indicator showing token usage
 *
 * **M0.6 Implementation**: User input card for task instructions.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Submission state for the instructions card.
 */
export type SubmissionState = 'idle' | 'submitting' | 'unconfirmed' | 'confirmed';

/**
 * Props for the InstructionsCard component.
 */
export interface InstructionsCardProps {
  /** Callback when instructions are submitted */
  onSubmit: (text: string) => void;
  /** Callback when stop button is clicked (during agent execution) */
  onStop?: () => void;
  /** Callback when models button is clicked */
  onModelsClick?: () => void;
  /** Callback when options button is clicked */
  onOptionsClick?: () => void;
  /** Whether an agent is currently processing */
  isProcessing?: boolean;
  /** Current submission state */
  submissionState?: SubmissionState;
  /** Context window usage percentage (0-100) */
  contextUsagePercent?: number;
  /** Whether in fork mode (positioned at a fork point) */
  isForkMode?: boolean;
  /** Placeholder text for the input */
  placeholder?: string;
  /** Initial text value */
  initialText?: string;
  /** Whether the input is disabled */
  disabled?: boolean;
}

// =============================================================================
// Helper Components
// =============================================================================

/**
 * Context window indicator circle.
 */
function ContextIndicator(props: { percent: number }): JSX.Element {
  // Circle parameters
  const radius = 8;
  const circumference = 2 * Math.PI * radius;
  const strokeDashoffset = () => circumference - (props.percent / 100) * circumference;

  // Color based on usage level
  const getColor = () => {
    if (props.percent >= 90) return 'text-red-400';
    if (props.percent >= 70) return 'text-yellow-400';
    return 'text-cyan-400';
  };

  return (
    <div
      class="relative flex items-center justify-center"
      title={`Context: ${props.percent}% used`}
      aria-label={`Context window ${props.percent}% used`}
      data-testid="context-indicator"
    >
      <svg class="w-6 h-6 -rotate-90" viewBox="0 0 24 24">
        {/* Background circle */}
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          class="text-muted"
        />
        {/* Progress circle */}
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-dasharray={String(circumference)}
          stroke-dashoffset={strokeDashoffset()}
          class={`${getColor()} transition-all duration-300`}
        />
      </svg>
      {/* Percentage text (hidden for small sizes) */}
      <span class="sr-only">{props.percent}%</span>
    </div>
  );
}

/**
 * Spinner component for loading states.
 */
function Spinner(): JSX.Element {
  return (
    <svg class="w-4 h-4 animate-spin" fill="none" viewBox="0 0 24 24" data-testid="spinner">
      <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
      <path
        class="opacity-75"
        fill="currentColor"
        d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"
      />
    </svg>
  );
}

// =============================================================================
// Component
// =============================================================================

/**
 * InstructionsCard component for user input.
 *
 * Features:
 * - Text area for entering instructions
 * - Model selector button
 * - GO/STOP button based on state
 * - Options button
 * - Submission state feedback
 * - Fork mode styling
 * - Context usage indicator
 */
export function InstructionsCard(props: InstructionsCardProps): JSX.Element {
  const [text, setText] = createSignal(props.initialText ?? '');
  const [isFocused, setIsFocused] = createSignal(false);

  // Derived state
  const isDisabled = () =>
    props.disabled ||
    props.submissionState === 'submitting' ||
    props.submissionState === 'unconfirmed';

  const canSubmit = () => text().trim().length > 0 && !isDisabled();

  // Handle submission
  const handleSubmit = () => {
    if (!canSubmit()) return;
    props.onSubmit(text().trim());
    // Clear text on successful initiation (optimistic)
    if (props.submissionState !== 'submitting') {
      setText('');
    }
  };

  // Handle key press (Ctrl+Enter or Cmd+Enter to submit)
  const handleKeyDown = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      handleSubmit();
    }
  };

  // Get button label based on state
  const getButtonLabel = () => {
    if (props.isProcessing) return 'STOP';
    if (props.submissionState === 'submitting') return 'Sending...';
    if (props.submissionState === 'unconfirmed') return 'Confirming...';
    return 'GO';
  };

  // Get button style based on state
  const getButtonClasses = () => {
    if (props.isProcessing) {
      return 'bg-red-500/20 border-red-500/50 text-red-400 hover:bg-red-500/30';
    }
    if (!canSubmit()) {
      return 'bg-surface-hover border-default text-muted cursor-not-allowed';
    }
    return 'bg-cyan-500/20 border-cyan-500/50 text-brand-primary hover:bg-cyan-500/30';
  };

  return (
    <div
      class={`
        relative
        bg-surface-overlay border rounded-lg
        transition-all duration-200
        ${
          props.isForkMode
            ? 'border-yellow-500/50 ring-1 ring-yellow-500/20'
            : isFocused()
              ? 'border-cyan-500/50 ring-1 ring-cyan-500/20'
              : 'border-default hover:border-default'
        }
      `}
      data-testid="instructions-card"
      data-submission-state={props.submissionState ?? 'idle'}
      data-fork-mode={props.isForkMode ?? false}
    >
      {/* Fork mode indicator */}
      <Show when={props.isForkMode}>
        <div
          class={`
            absolute -top-3 left-4 z-10
            inline-flex items-center gap-1.5
            px-2 py-0.5 rounded-full
            bg-surface-overlay border border-yellow-500/50
            text-xs font-medium text-yellow-400
          `}
          data-testid="fork-indicator"
        >
          <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M8 7h12m0 0l-4-4m4 4l-4 4m0 6H4m0 0l4 4m-4-4l4-4"
            />
          </svg>
          <span>Fork Point</span>
        </div>
      </Show>

      {/* Text input area */}
      <div class="p-3 pb-2">
        <textarea
          value={text()}
          onInput={e => setText(e.currentTarget.value)}
          onFocus={() => setIsFocused(true)}
          onBlur={() => setIsFocused(false)}
          onKeyDown={handleKeyDown}
          placeholder={props.placeholder ?? 'Enter your instructions...'}
          disabled={isDisabled()}
          rows={3}
          class={`
            w-full
            bg-transparent
            text-heading text-sm
            placeholder-muted
            resize-none
            outline-none
            ${isDisabled() ? 'opacity-50 cursor-not-allowed' : ''}
          `}
          data-testid="instructions-input"
          aria-label="Instructions input"
        />
      </div>

      {/* Action bar */}
      <div
        class={`
          flex items-center justify-between
          px-3 py-2
          border-t border-default
        `}
      >
        {/* Left side: Model selector */}
        <div class="flex items-center gap-2">
          <button
            onClick={e => {
              e.stopPropagation();
              props.onModelsClick?.();
            }}
            class={`
              inline-flex items-center gap-1.5
              px-2 py-1 rounded
              text-xs font-medium
              bg-surface-hover border border-default
              text-primary
              hover:bg-surface-hover hover:text-heading
              transition-colors duration-200
            `}
            title="Select model"
            aria-label="Select model"
            data-testid="models-button"
          >
            <span>MODELS</span>
          </button>
        </div>

        {/* Right side: Context indicator, Options, GO/STOP */}
        <div class="flex items-center gap-2">
          {/* Context indicator */}
          <Show when={props.contextUsagePercent !== undefined}>
            <ContextIndicator percent={props.contextUsagePercent!} />
          </Show>

          {/* Options button */}
          <button
            onClick={e => {
              e.stopPropagation();
              props.onOptionsClick?.();
            }}
            class={`
              inline-flex items-center
              px-2 py-1 rounded
              text-xs font-medium
              bg-surface-hover border border-default
              text-primary
              hover:bg-surface-hover hover:text-heading
              transition-colors duration-200
            `}
            title="Options"
            aria-label="Options"
            data-testid="options-button"
          >
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M4 6h16M4 12h16M4 18h16"
              />
            </svg>
          </button>

          {/* GO/STOP button */}
          <button
            onClick={e => {
              e.stopPropagation();
              if (props.isProcessing) {
                props.onStop?.();
              } else {
                handleSubmit();
              }
            }}
            disabled={!props.isProcessing && !canSubmit()}
            class={`
              inline-flex items-center gap-1.5
              px-3 py-1 rounded
              text-xs font-bold
              border
              transition-colors duration-200
              ${getButtonClasses()}
            `}
            title={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            aria-label={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            data-testid="submit-button"
          >
            {/* Loading spinner */}
            <Show
              when={
                props.submissionState === 'submitting' || props.submissionState === 'unconfirmed'
              }
            >
              <Spinner />
            </Show>

            {/* Stop icon */}
            <Show when={props.isProcessing && props.submissionState !== 'submitting'}>
              <svg class="w-3 h-3" fill="currentColor" viewBox="0 0 24 24">
                <rect x="6" y="6" width="12" height="12" rx="1" />
              </svg>
            </Show>

            <span>{getButtonLabel()}</span>
          </button>
        </div>
      </div>

      {/* Submission state feedback */}
      <Show when={props.submissionState === 'unconfirmed'}>
        <div
          class={`
            absolute bottom-full left-1/2 -translate-x-1/2 mb-2
            px-2 py-1 rounded
            bg-yellow-500/20 border border-yellow-500/30
            text-xs text-yellow-400
          `}
          data-testid="unconfirmed-indicator"
        >
          Waiting for server confirmation...
        </div>
      </Show>

      <Show when={props.submissionState === 'confirmed'}>
        <div
          class={`
            absolute bottom-full left-1/2 -translate-x-1/2 mb-2
            px-2 py-1 rounded
            bg-green-500/20 border border-green-500/30
            text-xs text-green-400
          `}
          data-testid="confirmed-indicator"
        >
          Submitted successfully
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default InstructionsCard;
