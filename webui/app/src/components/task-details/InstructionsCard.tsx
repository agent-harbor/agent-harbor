/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InstructionsCard -- Unified task entry component used across all contexts:
 * task feed (with repo/branch/model selectors), task details (session chat),
 * new task page, and fork points.
 *
 * Features (all optional, controlled by props):
 * - Text area for user input with auto-save indicator
 * - TomSelect-based repository and branch selectors
 * - ModelMultiSelect with instance counters
 * - Arena mode toggle
 * - Validation error badges
 * - Spec suggestions panel
 * - LaunchOptionsModal for advanced settings
 * - Fork mode styling
 * - Context usage indicator
 * - GO/STOP button
 * - Remove button (for draft cards)
 */

import { createSignal, Show, For, type JSX } from 'solid-js';

import { ModelsDropdown, type ModelEntry } from '~/components/common/ModelsDropdown';
import { Icon } from '~/components/common/Icon';
import { SaveStatus } from '~/components/task-feed/draft/SaveStatus';
import type { SaveStatusType } from '~/components/task-feed/draft/SaveStatus';
import {
  SpecSuggestionsPanel,
  type SpecSuggestionsPanelProps,
} from '~/components/task-feed/draft/SpecSuggestionsPanel';
import { LaunchOptionsModal } from '~/components/task-feed/draft/LaunchOptionsModal';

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

  // -- Workspace/repo controls (task-feed / new-task variant) --
  /** Whether to show workspace/repo selector */
  showWorkspaceControls?: boolean;
  /** Selected workspace/repo name (displayed in trigger button) */
  workspaceName?: string;
  /** Callback when workspace button is clicked (opens workspace picker) */
  onWorkspaceClick?: () => void;
  /** Selected branch name */
  branchName?: string;
  /** Callback when branch button is clicked (opens branch picker) */
  onBranchClick?: () => void;

  // -- Model selection --
  /** Whether to show the model selector */
  showModelSelector?: boolean;
  /** Available models (from API — arena options prefixed with ⚔) */
  availableModels?: string[];
  /** Selected models with instance counts */
  selectedModels?: ModelEntry[];
  /** Callback when model selection changes */
  onModelsChange?: (models: ModelEntry[]) => void;

  // -- Auto-save --
  /** Save status for auto-save indicator */
  saveStatus?: SaveStatusType;

  // -- Validation --
  /** Validation error messages */
  validationErrors?: string[];

  // -- Spec suggestions --
  /** Spec suggestions panel props */
  specSuggestions?: SpecSuggestionsPanelProps;

  // -- Options --
  /** Callback when options button is clicked (if not provided, uses built-in LaunchOptionsModal) */
  onOptionsClick?: () => void;

  // -- Draft management --
  /** Callback to remove this draft (shows remove button) */
  onRemove?: () => void;

  // -- Text input callbacks --
  /** Callback on text input */
  onPromptInput?: (text: string) => void;
  /** Callback on keydown in textarea */
  onPromptKeyDown?: (e: KeyboardEvent) => void;
  /** Callback when textarea is focused */
  onPromptFocus?: () => void;
  /** Ref registration for textarea */
  registerPromptTextarea?: (el: HTMLTextAreaElement) => void;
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
      class="flex items-center gap-1"
      title={`Context: ${props.percent}% used`}
      aria-label={`Context window ${props.percent}% used`}
      data-testid="context-indicator"
    >
      <svg class="w-4 h-4 -rotate-90" viewBox="0 0 24 24">
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2.5"
          class="text-gray-700"
        />
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2.5"
          stroke-linecap="round"
          stroke-dasharray={String(circumference)}
          stroke-dashoffset={strokeDashoffset()}
          class={`${getColor()} transition-all duration-300`}
        />
      </svg>
      <span class={`text-[9px] font-mono ${getColor()}`}>{props.percent}%</span>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function InstructionsCard(props: InstructionsCardProps): JSX.Element {
  const [text, setText] = createSignal(props.initialText ?? '');
  const [isFocused, setIsFocused] = createSignal(false);
  const [showOptions, setShowOptions] = createSignal(false);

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
    props.onPromptKeyDown?.(e);
  };

  const handleInput = (value: string) => {
    setText(value);
    props.onPromptInput?.(value);
  };

  const getButtonLabel = () => {
    if (props.isProcessing) return 'STOP';
    if (props.submissionState === 'submitting') return '...';
    if (props.submissionState === 'unconfirmed') return '...';
    return 'Go';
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
        font-mono text-[10px] leading-relaxed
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

      {/* Remove button (draft mode) */}
      <Show when={props.onRemove}>
        <button
          onClick={() => props.onRemove?.()}
          class="absolute top-1 right-1 flex h-7 w-7 cursor-pointer items-center justify-center rounded text-muted text-[11px] transition-colors hover:bg-red-900/50 hover:text-red-400 focus-visible:ring-2 focus-visible:ring-cyan-400"
          aria-label="Remove draft"
          title="Remove draft task"
        >
          <Icon variant="close" size="xs" />
        </button>
      </Show>

      {/* Text input area */}
      <div class="relative p-3 pb-2">
        <textarea
          ref={props.registerPromptTextarea}
          value={text()}
          onInput={e => handleInput(e.currentTarget.value)}
          onFocus={() => {
            setIsFocused(true);
            props.onPromptFocus?.();
          }}
          onBlur={() => setIsFocused(false)}
          onKeyDown={handleKeyDown}
          placeholder={props.placeholder ?? 'Enter your instructions...'}
          disabled={isDisabled()}
          rows={3}
          class={`
            w-full bg-transparent text-primary text-[11px] font-mono
            placeholder-muted resize-none outline-none
            ${isDisabled() ? 'opacity-50 cursor-not-allowed' : ''}
            ${props.onRemove ? 'pr-8' : ''}
          `}
          data-testid="instructions-input"
          aria-label="Instructions input"
        />
      </div>

      {/* Spec suggestions panel */}
      <Show when={props.specSuggestions?.isPanelVisible}>
        <SpecSuggestionsPanel {...props.specSuggestions!} />
      </Show>

      {/* Validation errors */}
      <Show when={props.validationErrors && props.validationErrors.length > 0}>
        <div class="mx-3 mb-2 flex flex-wrap gap-1.5 text-[10px]" data-testid="validation-errors">
          <For each={props.validationErrors}>
            {error => (
              <span class="rounded border border-red-900/50 bg-red-900/10 px-1.5 py-0.5 text-red-400">
                {error}
              </span>
            )}
          </For>
        </div>
      </Show>

      {/* Action bar — single row with all controls */}
      <div class="flex items-center gap-1.5 px-3 py-2 border-t border-default overflow-visible">
        {/* Workspace button (WorkspaceSwitcher-style) */}
        <Show when={props.showWorkspaceControls}>
          <button
            onClick={() => props.onWorkspaceClick?.()}
            class="flex items-center gap-1.5 rounded-lg px-2 py-1 text-[10px] font-mono text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors cursor-pointer flex-shrink-0"
            data-testid="workspace-selector"
          >
            <span class="flex h-5 w-5 items-center justify-center rounded bg-brand-primary/20 text-[8px] font-bold text-brand-primary">
              {(props.workspaceName ?? 'R')[0]!.toUpperCase()}
            </span>
            <span class="truncate max-w-[80px]">{props.workspaceName ?? 'Repo'}</span>
            <span class="text-muted">/</span>
            <span class="truncate max-w-[80px] text-brand">{props.branchName ?? 'branch'}</span>
            <svg
              class="w-3 h-3 text-muted flex-shrink-0"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </button>
        </Show>

        {/* Model selector (ModelsDropdown with arena modes) */}
        <Show when={props.showModelSelector}>
          <div class="flex-1 min-w-0">
            <ModelsDropdown
              compact
              {...(props.availableModels ? { availableModels: props.availableModels } : {})}
              {...(props.selectedModels ? { selectedModels: props.selectedModels } : {})}
              {...(props.onModelsChange ? { onSelectionChange: props.onModelsChange } : {})}
              placeholder="Models"
            />
          </div>
        </Show>

        {/* Right controls: save + context + options + GO/STOP */}
        <div class="flex items-center gap-1.5 flex-shrink-0 ml-auto">
          <Show when={props.saveStatus}>
            <SaveStatus status={props.saveStatus!} />
          </Show>
          <Show when={props.contextUsagePercent !== undefined}>
            <ContextIndicator percent={props.contextUsagePercent!} />
          </Show>
          <button
            onClick={e => {
              e.stopPropagation();
              if (props.onOptionsClick) {
                props.onOptionsClick();
              } else {
                setShowOptions(true);
              }
            }}
            class="flex items-center justify-center h-7 w-7 border rounded-md text-muted border-default hover:text-primary hover:border-default transition-colors cursor-pointer focus-visible:ring-2 focus-visible:ring-cyan-400"
            title="Advanced launch options"
            aria-label="Launch options"
            data-testid="options-button"
          >
            ≡
          </button>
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
            class={`inline-flex items-center gap-1 px-2.5 h-7 rounded border text-[10px] font-bold transition-colors duration-200 cursor-pointer focus-visible:ring-2 focus-visible:ring-cyan-400 ${getButtonClasses()}`}
            title={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            aria-label={props.isProcessing ? 'Stop agent' : 'Submit instructions'}
            data-testid="submit-button"
          >
            <Show when={props.isProcessing && props.submissionState !== 'submitting'}>
              <svg class="w-3 h-3" fill="currentColor" viewBox="0 0 24 24">
                <rect x="6" y="6" width="12" height="12" rx="1" />
              </svg>
            </Show>
            <Show
              when={
                props.submissionState === 'submitting' || props.submissionState === 'unconfirmed'
              }
            >
              <span class="animate-pulse">...</span>
            </Show>
            <Show
              when={
                !props.isProcessing &&
                props.submissionState !== 'submitting' &&
                props.submissionState !== 'unconfirmed'
              }
            >
              <span>⏎</span>
            </Show>
            <span>{getButtonLabel()}</span>
          </button>
        </div>
      </div>

      {/* Built-in LaunchOptionsModal */}
      <Show when={!props.onOptionsClick}>
        <LaunchOptionsModal
          isOpen={showOptions()}
          onClose={() => setShowOptions(false)}
          onApply={options => console.log('Launch options:', options)}
        />
      </Show>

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
