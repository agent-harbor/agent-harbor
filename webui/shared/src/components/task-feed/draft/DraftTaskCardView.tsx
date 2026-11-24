/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftTaskCardView — Pure presentational component for a draft task card.
 *
 * Design matches the NewTaskForm demo from agent-harbor.com:
 * - Floating label title (positioned on border like a fieldset legend)
 * - Cyan/brand colored border
 * - Monospace font with small text
 * - Badge-style selectors with icons
 * - Styled "Go" button
 */

import { Show, For, createSignal } from 'solid-js';

import type { DraftCardViewProps } from '../../../viewmodel/draft-card-vm.js';
import { SaveStatus } from './SaveStatus.js';
import { ModelMultiSelect } from './ModelMultiSelect.js';
import { TomSelectComponent } from '../../common/TomSelect.js';
import { Icon } from '../../common/Icon/index.js';
import type { DraftRepository } from './draftCardUtils.js';
import { sessionCardSurface } from '../session/SessionCardView.js';
import { LaunchOptionsModal } from './LaunchOptionsModal.js';
import { SpecSuggestionsPanel } from './SpecSuggestionsPanel.js';

/**
 * A toolbar selector (repository, branch, models): a 28 px box in the look of
 * every single-line select (app.css: the input fill, the >= 3:1 interactive
 * edge, 6 px radius), an icon segment, then the control. The dashboard's
 * filter selects (`FilterSelect`) are that select look at the same height.
 */
const DRAFT_SELECT =
  'flex h-7 items-center rounded-md border border-bdr-interactive bg-surface-input';

/**
 * Pure presentational view for a draft task card.
 * Matches the visual style of the NewTaskForm demo on agent-harbor.com.
 */
export const DraftTaskCardView = (props: DraftCardViewProps) => {
  const [arenaMode, setArenaMode] = createSignal(false);
  const [showOptions, setShowOptions] = createSignal(false);

  return (
    <article
      id={`draft-task-${props.draftId}`}
      data-testid="draft-task-card"
      aria-selected={props.isSelected}
      aria-label="New task"
      // The session cards' frame and surface (one card family, DASH-20/54):
      // a >= 3:1 edge in both themes, a brand edge and ring when selected or
      // being typed in, no glow.
      class={`
        group relative rounded-lg border font-mono text-[11px] leading-relaxed
        transition-colors duration-200
        ${sessionCardSurface({ selected: Boolean(props.isSelected) })}
        ${props.isSelected ? '' : 'focus-within:border-brand'}
      `}
    >
      {/* The reviewed design's compact box (the story's InstructionsCard): the
          prompt on top, a divided toolbar below. The "New Task" legend that sat on
          the border is gone with the old look; the card keeps its name as an
          aria-label. */}

      {/* Remove draft button */}
      <button
        onClick={() => {
          props.onRemove();
        }}
        class={`
          absolute top-1 right-1 flex h-7 w-7 cursor-pointer items-center
          justify-center rounded text-muted text-[11px] transition-colors
          hover:bg-status-error/15 hover:text-status-error-text
          focus-visible:ring-2 focus-visible:ring-brand
        `}
        aria-label="Remove draft"
        title="Remove draft task"
      >
        <Icon variant="close" size="xs" />
      </button>

      {/* Prompt area - matches website's text input style */}
      <div class="relative px-3 pt-2 pb-3">
        <textarea
          ref={props.registerPromptTextarea}
          data-testid="draft-task-textarea"
          value={props.prompt}
          onInput={event => {
            props.onPromptInput(event.currentTarget.value);
          }}
          onKeyDown={props.onPromptKeyDown}
          onFocus={props.onPromptFocus}
          placeholder={props.promptPlaceholder}
          class={`
            w-full resize-none rounded-md border-0 bg-transparent p-0 pr-16
            text-[11px] text-primary font-mono
            placeholder:text-muted
            focus:ring-0 focus:outline-none
          `}
          rows="3"
          aria-label="Task description"
        />

        <div class="absolute right-3 bottom-2">
          <SaveStatus status={props.saveStatus} />
        </div>
      </div>

      {/* Spec suggestions panel */}
      <Show when={props.specSuggestions.isPanelVisible}>
        <SpecSuggestionsPanel {...props.specSuggestions} />
      </Show>

      {/* Validation errors */}
      <Show when={props.validationErrors && props.validationErrors.length > 0}>
        <div class="mx-3 mb-2 flex flex-wrap gap-1.5 text-[11px]" data-testid="validation-errors">
          <For each={props.validationErrors}>
            {error => (
              <span class="rounded border border-status-error/50 bg-status-error/10 px-1.5 py-0.5 text-status-error-text">
                {error}
              </span>
            )}
          </For>
        </div>
      </Show>

      {/* Execution controls - badge-style layout */}
      {/* The controls are UI, not code: the UI face at 12 px, the filter row's
          select size (the prompt above stays mono). */}
      <div class="flex flex-wrap items-center gap-1.5 overflow-visible border-t border-bdr-subtle px-3 py-1.5 font-[family-name:var(--font-manrope)] text-xs">
        {/* Arena mode toggle */}
        <button
          class={`
            self-center flex items-center gap-1
            rounded-md border px-1.5 py-1 h-7
            text-xs font-bold
            transition-colors duration-150 cursor-pointer
            focus-visible:ring-2 focus-visible:ring-brand
          `}
          classList={{
            'text-brand border-brand bg-brand/10': arenaMode(),
            'text-secondary border-bdr-interactive hover:text-primary hover:bg-surface-hover':
              !arenaMode(),
          }}
          aria-label="Toggle arena mode"
          title="Arena mode: run two agents side-by-side"
          onClick={() => setArenaMode(!arenaMode())}
        >
          ⚔ ARENA
        </button>

        {/* Repository badge-style selector */}
        <div class="flex items-center">
          <div class={DRAFT_SELECT}>
            <span class="flex items-center gap-1 border-r border-bdr-interactive px-1.5 py-1 text-secondary">
              <Icon variant="folder" size="xs" />
            </span>
            <TomSelectComponent<DraftRepository>
              id="repo-select"
              items={props.availableRepositories}
              selectedItem={props.selectedRepository}
              onSelect={props.onRepositoryChange}
              getDisplayText={(repository: DraftRepository) => repository.name}
              getKey={(repository: DraftRepository) => repository.id}
              getSearchTokens={(repository: DraftRepository) => {
                const base = repository.name.replace(/[^a-z0-9]/gi, '');
                return [base, ...(repository.keywords ?? [])];
              }}
              placeholder="Repository"
              class="w-36 border-0 bg-transparent text-xs truncate"
              testId="repo-selector"
            />
          </div>
        </div>

        {/* Repository-free tasks have no branch to select. */}
        <Show when={props.selectedRepository?.mode !== 'none'}>
          <div class="flex items-center">
            <div class={DRAFT_SELECT}>
              <span class="flex items-center gap-1 border-r border-bdr-interactive px-1.5 py-1 text-brand">
                <Icon variant="book" size="xs" />
              </span>
              <TomSelectComponent
                id="branch-select"
                items={props.availableBranches}
                selectedItem={props.selectedBranch}
                onSelect={props.onBranchChange}
                getDisplayText={(branch: string) => branch}
                getKey={(branch: string) => branch}
                getSearchTokens={(branch: string) => [branch.replace(/[^a-z0-9]/gi, '')]}
                placeholder="Branch"
                class="w-24 border-0 bg-transparent text-xs"
                testId="branch-selector"
              />
            </div>
          </div>
        </Show>

        {/* Model badge-style selector */}
        <div class="flex items-center">
          <div class={DRAFT_SELECT}>
            <span
              class="flex items-center gap-1 border-r border-bdr-interactive px-1.5 py-1"
              classList={{
                'text-brand': arenaMode(),
                'text-status-queued-text': !arenaMode(),
              }}
            >
              <Show when={arenaMode()} fallback={<Icon variant="cpu" size="xs" />}>
                <span class="text-xs font-bold">1ST</span>
              </Show>
            </span>
            <ModelMultiSelect
              availableModels={props.availableModels}
              selectedModels={props.agentSelections}
              onSelectionChange={props.onAgentSelectionsChange}
              placeholder="Models"
              testId="model-selector"
              class="min-w-[200px] border-0 bg-transparent text-xs"
            />
          </div>
        </div>

        {/* Arena mode: VS separator and opponent placeholder */}
        <Show when={arenaMode()}>
          <span class="self-center text-xs font-bold text-secondary">VS</span>
          <div class="flex items-center">
            <div class="flex h-7 items-center rounded-md border border-status-error/50 bg-surface-input">
              <span class="flex items-center gap-1 border-r border-status-error/50 px-1.5 py-1 text-xs font-bold text-status-error-text">
                🆚
              </span>
              <span class="px-2 py-1 text-xs text-secondary">Select opponent...</span>
            </div>
          </div>
        </Show>

        {/* Right side: Options + Go */}
        <div class="ml-auto flex items-center gap-1.5 self-center">
          {/* Options button */}
          <button
            class={`
              text-xs flex items-center justify-center
              h-7 w-7
              border rounded-md
              text-secondary border-bdr-interactive
              hover:text-primary hover:bg-surface-hover
              transition-colors duration-150 cursor-pointer
              focus-visible:ring-2 focus-visible:ring-brand
            `}
            aria-label="Launch options"
            title="Advanced launch options"
            onClick={() => setShowOptions(true)}
          >
            ≡
          </button>

          {/* Go button - styled like website */}
          <button
            onClick={() => {
              props.onSubmit();
            }}
            disabled={Boolean(!props.canSubmit || props.isSubmitting)}
            class={`
              text-xs flex items-center gap-1
              border rounded px-2.5 h-7
              transition-colors duration-150 cursor-pointer
              focus-visible:ring-2 focus-visible:ring-brand
            `}
            classList={{
              'text-status-success-text border-status-success/60 bg-status-success/10 hover:bg-status-success/20':
                Boolean(props.canSubmit && !props.isSubmitting),
              'text-muted border-bdr-interactive bg-transparent cursor-not-allowed': Boolean(
                !props.canSubmit || props.isSubmitting,
              ),
            }}
            aria-label="Create task"
          >
            <Show when={props.isSubmitting} fallback={<>⏎ Go</>}>
              <span class="animate-pulse">...</span>
            </Show>
          </button>
        </div>
      </div>
      <LaunchOptionsModal
        isOpen={showOptions()}
        onClose={() => setShowOptions(false)}
        extras={props.launchExtras}
        {...(props.launchFleet !== undefined ? { fleet: props.launchFleet } : {})}
        {...(props.launchAccounts !== undefined ? { accounts: props.launchAccounts } : {})}
        onApply={options => props.onApplyLaunchOptions(options)}
      />
    </article>
  );
};
