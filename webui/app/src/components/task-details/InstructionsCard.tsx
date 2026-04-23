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

import {
  ModelMultiSelect,
  type AgentSelection,
} from '~/components/task-feed/draft/ModelMultiSelect';
import { TomSelectComponent } from '~/components/common/TomSelect';
import { Icon } from '~/components/common/Icon';
import { SaveStatus } from '~/components/task-feed/draft/SaveStatus';
import type { SaveStatusType } from '~/components/task-feed/draft/SaveStatus';
import {
  SpecSuggestionsPanel,
  type SpecSuggestionsPanelProps,
} from '~/components/task-feed/draft/SpecSuggestionsPanel';
import { LaunchOptionsModal } from '~/components/task-feed/draft/LaunchOptionsModal';
import type { DraftRepository } from '~/components/task-feed/draft/draftCardUtils';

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
  /** Whether to show workspace/repo/branch selectors */
  showWorkspaceControls?: boolean;
  /** Available repositories (from API) */
  availableRepositories?: DraftRepository[];
  /** Selected repository */
  selectedRepository?: DraftRepository | null;
  /** Callback when repository changes */
  onRepositoryChange?: (repo: DraftRepository | null) => void;
  /** Available branches (from API) */
  availableBranches?: string[];
  /** Selected branch */
  selectedBranch?: string;
  /** Callback when branch changes */
  onBranchChange?: (branch: string | null) => void;

  // -- Model selection --
  /** Whether to show the model selector */
  showModelSelector?: boolean;
  /** Available models (from API — includes arena options at the top) */
  availableModels?: string[];
  /** Selected models with instance counts */
  agentSelections?: AgentSelection[];
  /** Callback when model selection changes */
  onAgentSelectionsChange?: (selections: AgentSelection[]) => void;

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

      {/* Execution controls */}
      <div class="px-3 py-2 border-t border-default overflow-visible">
        {/* Row 1: Selectors (repo + branch + model) */}
        <div class="relative flex items-center gap-1.5">
          {/* Repository selector (task-feed variant) */}
          <Show when={props.showWorkspaceControls}>
            <div class="bg-surface-hover/80 rounded-md border border-default flex items-center h-7 flex-shrink-0">
              <span class="px-1.5 flex items-center text-muted border-r border-default">
                <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z"
                  />
                </svg>
              </span>
              <TomSelectComponent<DraftRepository>
                id="repo-select"
                items={props.availableRepositories ?? []}
                selectedItem={props.selectedRepository ?? null}
                onSelect={item => props.onRepositoryChange?.(item)}
                getDisplayText={(r: DraftRepository) => r.name}
                getKey={(r: DraftRepository) => r.id}
                getSearchTokens={(r: DraftRepository) => {
                  const base = r.name.replace(/[^a-z0-9]/gi, '');
                  return [base, ...(r.keywords ?? [])];
                }}
                placeholder="Repo"
                class="w-28 border-0 bg-transparent text-[10px]"
                testId="repo-selector"
              />
            </div>

            {/* Branch selector */}
            <div class="bg-surface-hover/80 rounded-md border border-default flex items-center h-7 flex-shrink-0 max-w-[160px] overflow-hidden">
              <span class="px-1.5 flex items-center text-brand border-r border-default">
                <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M7 7h10M7 12h10M7 17h10"
                  />
                </svg>
              </span>
              <TomSelectComponent
                id="branch-select"
                items={props.availableBranches ?? []}
                selectedItem={props.selectedBranch ?? ''}
                onSelect={item => props.onBranchChange?.(item)}
                getDisplayText={(b: string) => b}
                getKey={(b: string) => b}
                getSearchTokens={(b: string) => [b.replace(/[^a-z0-9]/gi, '')]}
                placeholder="Branch"
                class="w-28 border-0 bg-transparent text-[10px]"
                testId="branch-selector"
              />
            </div>
          </Show>

          {/* Model selector (arena options at top of dropdown) */}
          <Show when={props.showModelSelector}>
            <div class="relative flex-1 min-w-0">
              <div class="bg-surface-hover/80 rounded-md border border-default flex items-center min-h-[1.75rem]">
                <span class="px-1.5 flex items-center text-purple-400 border-r border-default flex-shrink-0">
                  <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M9.75 17L9 20l-1 1h8l-1-1-.75-3M3 13h18M5 17h14a2 2 0 002-2V5a2 2 0 00-2-2H5a2 2 0 00-2 2v10a2 2 0 002 2z"
                    />
                  </svg>
                </span>
                <ModelMultiSelect
                  availableModels={props.availableModels ?? []}
                  selectedModels={props.agentSelections ?? []}
                  onSelectionChange={selections => props.onAgentSelectionsChange?.(selections)}
                  placeholder="Models"
                  testId="model-selector"
                  class="flex-1 min-w-0 border-0 bg-transparent text-[10px]"
                />
              </div>
            </div>
          </Show>

          {/* Right controls (session context — no workspace, single row) */}
          <Show when={!props.showWorkspaceControls}>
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
                    props.submissionState === 'submitting' ||
                    props.submissionState === 'unconfirmed'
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
          </Show>
        </div>

        {/* Row 2: Controls (task-feed context — separate row for save/options/go) */}
        <Show when={props.showWorkspaceControls}>
          <div class="flex items-center gap-1.5 mt-1.5">
            <Show when={props.saveStatus}>
              <SaveStatus status={props.saveStatus!} />
            </Show>
            <Show when={props.contextUsagePercent !== undefined}>
              <ContextIndicator percent={props.contextUsagePercent!} />
            </Show>
            <div class="flex items-center gap-1.5">
              {/* Options button */}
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
                <Show when={props.isProcessing && props.submissionState !== 'submitting'}>
                  <svg class="w-3 h-3" fill="currentColor" viewBox="0 0 24 24">
                    <rect x="6" y="6" width="12" height="12" rx="1" />
                  </svg>
                </Show>
                <Show
                  when={
                    props.submissionState === 'submitting' ||
                    props.submissionState === 'unconfirmed'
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
        </Show>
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
