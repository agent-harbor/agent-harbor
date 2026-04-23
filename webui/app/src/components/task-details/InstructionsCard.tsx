/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InstructionsCard -- Task entry card for user input with model selection,
 * optional workspace/branch selectors, and forking support.
 *
 * Used in both task-feed (full controls) and task-details (session controls).
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background: bg-surface-overlay
 * - Borders: border-default, cyan focus ring
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, type JSX } from 'solid-js';

import { ModelsDropdown } from '~/components/common/ModelsDropdown';
import { Icon } from '~/components/common/Icon';

// =============================================================================
// Types
// =============================================================================

export type SubmissionState = 'idle' | 'submitting' | 'unconfirmed' | 'confirmed';

export interface InstructionsCardProps {
  /** Callback when instructions are submitted */
  onSubmit: (text: string) => void;
  /** Callback when stop button is clicked */
  onStop?: () => void;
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

  // -- Model selection --
  /** Whether to show the inline model selector */
  showModelSelector?: boolean;

  // -- Workspace/repo controls (task-feed variant) --
  /** Whether to show workspace/repo/branch selectors */
  showWorkspaceControls?: boolean;
  /** Selected workspace/repo name */
  workspaceName?: string;
  /** Callback when workspace selector is clicked */
  onWorkspaceClick?: () => void;
  /** Selected branch name */
  branchName?: string;
  /** Callback when branch selector is clicked */
  onBranchClick?: () => void;

  // -- Options --
  /** Callback when options button is clicked */
  onOptionsClick?: () => void;
}

// =============================================================================
// Helper Components
// =============================================================================

function ContextIndicator(props: { percent: number }): JSX.Element {
  const radius = 8;
  const circumference = 2 * Math.PI * radius;
  const strokeDashoffset = () => circumference - (props.percent / 100) * circumference;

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
      <svg class="w-5 h-5 -rotate-90" viewBox="0 0 24 24">
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          class="text-surface-hover"
        />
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
      <span class="sr-only">{props.percent}%</span>
    </div>
  );
}

function Spinner(): JSX.Element {
  return (
    <svg class="w-3.5 h-3.5 animate-spin" fill="none" viewBox="0 0 24 24" data-testid="spinner">
      <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
      <path
        class="opacity-75"
        fill="currentColor"
        d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"
      />
    </svg>
  );
}

/**
 * Badge-style selector button used for workspace and branch.
 */
function SelectorBadge(props: {
  icon: JSX.Element;
  label: string;
  onClick?: () => void;
  accentClass?: string;
}): JSX.Element {
  return (
    <button
      onClick={e => {
        e.stopPropagation();
        props.onClick?.();
      }}
      class="flex items-center bg-surface-hover/80 rounded-md border border-default h-7 text-[10px] hover:border-brand/30 transition-colors cursor-pointer"
    >
      <span
        class={`px-1.5 py-1 flex items-center gap-1 border-r border-default ${props.accentClass ?? 'text-muted'}`}
      >
        {props.icon}
      </span>
      <span class="px-2 py-1 text-secondary truncate max-w-[120px]">{props.label}</span>
      <span class="pr-1.5 text-muted">
        <svg class="w-2.5 h-2.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M19 9l-7 7-7-7"
          />
        </svg>
      </span>
    </button>
  );
}

// =============================================================================
// Component
// =============================================================================

export function InstructionsCard(props: InstructionsCardProps): JSX.Element {
  const [text, setText] = createSignal(props.initialText ?? '');
  const [isFocused, setIsFocused] = createSignal(false);

  const isDisabled = () =>
    props.disabled ||
    props.submissionState === 'submitting' ||
    props.submissionState === 'unconfirmed';

  const canSubmit = () => text().trim().length > 0 && !isDisabled();

  const handleSubmit = () => {
    if (!canSubmit()) return;
    props.onSubmit(text().trim());
    if (props.submissionState !== 'submitting') {
      setText('');
    }
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      handleSubmit();
    }
  };

  const getButtonLabel = () => {
    if (props.isProcessing) return 'STOP';
    if (props.submissionState === 'submitting') return '...';
    if (props.submissionState === 'unconfirmed') return '...';
    return 'GO';
  };

  const getButtonClasses = () => {
    if (props.isProcessing) {
      return 'bg-red-500/20 border-red-500/50 text-red-400 hover:bg-red-500/30';
    }
    if (!canSubmit()) {
      return 'bg-surface-hover border-default text-muted cursor-not-allowed';
    }
    return 'bg-green-900/10 border-green-900/50 text-green-400 hover:bg-green-900/20';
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
          class="absolute -top-3 left-4 z-10 inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full bg-surface-overlay border border-yellow-500/50 text-xs font-medium text-yellow-400"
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
            w-full bg-transparent text-heading text-sm
            placeholder-muted resize-none outline-none
            ${isDisabled() ? 'opacity-50 cursor-not-allowed' : ''}
          `}
          data-testid="instructions-input"
          aria-label="Instructions input"
        />
      </div>

      {/* Action bar */}
      <div class="flex flex-wrap items-center gap-1.5 px-3 py-2 border-t border-default">
        {/* Workspace/repo badge (optional) */}
        <Show when={props.showWorkspaceControls}>
          <SelectorBadge
            icon={<Icon variant="folder" size="xs" />}
            label={props.workspaceName ?? 'Repository'}
            {...(props.onWorkspaceClick ? { onClick: props.onWorkspaceClick } : {})}
          />
          <SelectorBadge
            icon={<Icon variant="book" size="xs" />}
            label={props.branchName ?? 'Branch'}
            {...(props.onBranchClick ? { onClick: props.onBranchClick } : {})}
            accentClass="text-brand"
          />
        </Show>

        {/* Model selector */}
        <Show when={props.showModelSelector}>
          <div class="flex-1 min-w-0">
            <ModelsDropdown compact />
          </div>
        </Show>

        {/* Right side: context + options + GO/STOP */}
        <div class="ml-auto flex items-center gap-1.5">
          {/* Context indicator */}
          <Show when={props.contextUsagePercent !== undefined}>
            <ContextIndicator percent={props.contextUsagePercent!} />
          </Show>

          {/* Options button */}
          <Show when={props.onOptionsClick}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onOptionsClick?.();
              }}
              class="flex items-center justify-center h-7 w-7 border rounded-md text-muted border-default hover:text-primary hover:border-default transition-colors cursor-pointer focus-visible:ring-2 focus-visible:ring-cyan-400"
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
          </Show>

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
              inline-flex items-center gap-1
              px-2.5 h-7 rounded border
              text-[10px] font-bold
              transition-colors duration-200 cursor-pointer
              focus-visible:ring-2 focus-visible:ring-cyan-400
              ${getButtonClasses()}
            `}
            title={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            aria-label={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            data-testid="submit-button"
          >
            <Show
              when={
                props.submissionState === 'submitting' || props.submissionState === 'unconfirmed'
              }
            >
              <Spinner />
            </Show>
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
          class="absolute bottom-full left-1/2 -translate-x-1/2 mb-2 px-2 py-1 rounded bg-yellow-500/20 border border-yellow-500/30 text-xs text-yellow-400"
          data-testid="unconfirmed-indicator"
        >
          Waiting for server confirmation...
        </div>
      </Show>

      <Show when={props.submissionState === 'confirmed'}>
        <div
          class="absolute bottom-full left-1/2 -translate-x-1/2 mb-2 px-2 py-1 rounded bg-green-500/20 border border-green-500/30 text-xs text-green-400"
          data-testid="confirmed-indicator"
        >
          Submitted successfully
        </div>
      </Show>
    </div>
  );
}

export default InstructionsCard;
